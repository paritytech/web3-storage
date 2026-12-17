// SPDX-License-Identifier: Apache-2.0

//! Checkpoint Manager for automated multi-provider checkpoint coordination.
//!
//! This module provides a reusable checkpoint management system that can be
//! used by any client that keeps data in a bucket (file system, database) to handle
//! the complexity of multi-provider signature collection and checkpoint submission.
//!
//! # Example
//!
//! ```ignore
//! use storage_client::checkpoint::{CheckpointManager, CheckpointConfig};
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! // Create manager with default config
//! let manager = CheckpointManager::new(
//!     "ws://localhost:2222",
//!     CheckpointConfig::default(),
//! ).await?;
//!
//! // Add provider endpoints
//! let manager = manager.with_provider("http://localhost:3333");
//!
//! // Submit checkpoint for a bucket
//! let bucket_id = 1u64;
//! let result = manager.submit_checkpoint(bucket_id).await;
//! # Ok(())
//! # }
//! ```

use crate::checkpoint_persistence::{
    CheckpointPersistence, PersistedCheckpointState, PersistenceConfig, StateBuilder,
};
use crate::convert;
use crate::substrate::{
    extrinsics, fetch_agreement_id, fetch_bucket, fetch_snapshot, SubstrateClient,
};
use crate::{CheckpointSignatureResponse, ClientError};
use sp_core::H256;
use sp_runtime::AccountId32;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use storage_primitives::{
    verify_consistency_proof, Advance, AgreementId, BucketId, Commitment, MmrConsistencyProof,
};
use storage_subxt::api;
use tokio::sync::{mpsc, RwLock};

// ============================================================================
// Configuration
// ============================================================================

/// Configuration for the Checkpoint Manager.
#[derive(Clone, Debug)]
pub struct CheckpointConfig {
    /// Maximum time to wait for provider responses.
    pub provider_timeout: Duration,
    /// Number of retries for failed provider queries.
    pub max_retries: u32,
    /// Base delay between retries (exponential backoff).
    pub retry_delay: Duration,
    /// Minimum percentage of providers that must agree (0-100).
    pub consensus_threshold_percent: u8,
    /// How long to cache provider info before refreshing.
    pub provider_cache_ttl: Duration,
}

impl Default for CheckpointConfig {
    fn default() -> Self {
        Self {
            provider_timeout: Duration::from_secs(30),
            max_retries: 3,
            retry_delay: Duration::from_secs(2),
            consensus_threshold_percent: 51,
            provider_cache_ttl: Duration::from_secs(300), // 5 minutes
        }
    }
}

// ============================================================================
// Provider Types
// ============================================================================

/// Information about a storage provider.
#[derive(Clone, Debug)]
pub struct ProviderInfo {
    /// Provider's account ID.
    pub account_id: AccountId32,
    /// HTTP endpoint for the provider.
    pub endpoint: String,
    /// Provider's public key for signature verification.
    pub public_key: Vec<u8>,
    /// Last time we successfully contacted this provider.
    pub last_seen: Option<Instant>,
    /// Current health status.
    pub status: ProviderStatus,
}

/// Health status of a provider.
#[derive(Clone, Debug, PartialEq)]
pub enum ProviderStatus {
    /// Provider is responding normally.
    Healthy,
    /// Provider is responding but with issues.
    Degraded { last_error: String },
    /// Provider is not responding.
    Unreachable { since: Instant },
    /// Status unknown (not yet checked).
    Unknown,
}

/// Provider health history for tracking reliability over time.
#[derive(Clone, Debug)]
pub struct ProviderHealthHistory {
    /// Provider account ID.
    pub account_id: AccountId32,
    /// Total number of requests made.
    pub total_requests: u64,
    /// Number of successful requests.
    pub successful_requests: u64,
    /// Number of failed requests.
    pub failed_requests: u64,
    /// Average response time in milliseconds.
    pub avg_response_time_ms: u64,
    /// Last N status changes for trend analysis.
    pub recent_statuses: VecDeque<(Instant, ProviderStatus)>,
    /// Last successful contact time.
    pub last_success: Option<Instant>,
    /// Last failure time.
    pub last_failure: Option<Instant>,
    /// Current consecutive failures.
    pub consecutive_failures: u32,
}

impl ProviderHealthHistory {
    /// Create a new health history.
    pub fn new(account_id: AccountId32) -> Self {
        Self {
            account_id,
            total_requests: 0,
            successful_requests: 0,
            failed_requests: 0,
            avg_response_time_ms: 0,
            recent_statuses: VecDeque::new(),
            last_success: None,
            last_failure: None,
            consecutive_failures: 0,
        }
    }

    /// Record a successful request.
    pub fn record_success(&mut self, response_time_ms: u64) {
        self.total_requests += 1;
        self.successful_requests += 1;
        self.consecutive_failures = 0;
        self.last_success = Some(Instant::now());

        // Update average response time
        let total = self.successful_requests;
        self.avg_response_time_ms =
            (self.avg_response_time_ms * (total - 1) + response_time_ms) / total;

        // Track status change
        self.add_status(ProviderStatus::Healthy);
    }

    /// Record a failed request.
    pub fn record_failure(&mut self, error: String) {
        self.total_requests += 1;
        self.failed_requests += 1;
        self.consecutive_failures += 1;
        self.last_failure = Some(Instant::now());

        // Track status change
        self.add_status(ProviderStatus::Degraded { last_error: error });
    }

    /// Add a status to the history (keep last 10).
    fn add_status(&mut self, status: ProviderStatus) {
        self.recent_statuses.push_back((Instant::now(), status));
        if self.recent_statuses.len() > 10 {
            self.recent_statuses.pop_front();
        }
    }

    /// Calculate success rate (0.0 to 1.0).
    pub fn success_rate(&self) -> f64 {
        if self.total_requests == 0 {
            return 1.0;
        }
        self.successful_requests as f64 / self.total_requests as f64
    }

    /// Check if provider is considered healthy (success rate > 80%, no recent failures).
    pub fn is_healthy(&self) -> bool {
        self.success_rate() > 0.8 && self.consecutive_failures < 3
    }

    /// Get current status based on history.
    pub fn current_status(&self) -> ProviderStatus {
        if self.consecutive_failures >= 5 {
            ProviderStatus::Unreachable {
                since: self.last_failure.unwrap_or_else(Instant::now),
            }
        } else if self.consecutive_failures > 0 || self.success_rate() < 0.8 {
            ProviderStatus::Degraded {
                last_error: format!(
                    "{} consecutive failures, {:.0}% success rate",
                    self.consecutive_failures,
                    self.success_rate() * 100.0
                ),
            }
        } else if self.total_requests == 0 {
            ProviderStatus::Unknown
        } else {
            ProviderStatus::Healthy
        }
    }
}

// ============================================================================
// Result Types
// ============================================================================

/// Result of collecting commitments from providers.
#[derive(Clone, Debug)]
pub struct CommitmentCollection {
    /// Bucket ID.
    pub bucket_id: BucketId,
    /// Majority MMR root (most providers agree on this).
    pub mmr_root: H256,
    /// Start sequence number.
    pub start_seq: u64,
    /// Number of leaves in the MMR.
    pub leaf_count: u64,
    /// Scheme-tagged signatures from agreeing providers.
    pub signatures: Vec<(AccountId32, sp_runtime::MultiSignature)>,
    /// Providers that agreed on the majority root.
    pub agreeing_providers: Vec<AccountId32>,
    /// Providers with different roots: (account_id, their_root).
    pub disagreeing_providers: Vec<(AccountId32, H256)>,
    /// Providers that couldn't be reached.
    pub unreachable_providers: Vec<AccountId32>,
    /// The bucket's on-chain snapshot when the responses were collected.
    pub snapshot: Option<Commitment>,
    /// Proof that the snapshot's MMR is a prefix of the majority
    /// commitment's MMR, from an agreeing provider, verified. Set only when
    /// `checkpoint` needs it ([`Self::needs_consistency_proof`]).
    pub consistency_proof: Option<MmrConsistencyProof>,
}

impl CommitmentCollection {
    /// The majority commitment.
    pub fn commitment(&self) -> Commitment {
        Commitment {
            mmr_root: self.mmr_root,
            start_seq: self.start_seq,
            leaf_count: self.leaf_count,
        }
    }

    /// Whether the majority commitment appends to or deletes from the
    /// current snapshot, so a checkpoint of it changes the bucket. `false`
    /// when it repeats the snapshot or moves it backwards.
    pub fn advances_snapshot(&self) -> bool {
        let snapshot = self.snapshot.unwrap_or(Commitment::empty(0));
        matches!(
            self.commitment().advance_over(&snapshot),
            Some(Advance::Append | Advance::Deletion)
        )
    }

    /// Whether `checkpoint` needs a consistency proof for the majority
    /// commitment: it appends to a snapshot with leaves.
    pub fn needs_consistency_proof(&self) -> bool {
        self.snapshot.is_some_and(|snapshot| {
            snapshot.leaf_count > 0
                && self.commitment().advance_over(&snapshot) == Some(Advance::Append)
        })
    }

    /// Whether `checkpoint` needs a consistency proof and no agreeing
    /// provider returned one that verifies.
    pub fn missing_consistency_proof(&self) -> bool {
        self.needs_consistency_proof() && self.consistency_proof.is_none()
    }
}

// ============================================================================
// Background Checkpoint Loop Types
// ============================================================================

/// Configuration for background batched checkpoints.
#[derive(Clone, Debug)]
pub struct BatchedCheckpointConfig {
    /// Interval between checkpoint submissions (in blocks or duration).
    pub interval: BatchedInterval,
    /// Whether to submit checkpoint even if no changes detected.
    pub submit_on_empty: bool,
    /// Maximum number of consecutive failures before pausing.
    pub max_consecutive_failures: u32,
    /// Delay after failure before retrying.
    pub failure_retry_delay: Duration,
}

impl Default for BatchedCheckpointConfig {
    fn default() -> Self {
        Self {
            interval: BatchedInterval::Blocks(100),
            submit_on_empty: false,
            max_consecutive_failures: 5,
            failure_retry_delay: Duration::from_secs(30),
        }
    }
}

/// Interval specification for batched checkpoints.
#[derive(Clone, Debug)]
pub enum BatchedInterval {
    /// Number of blocks between checkpoints.
    Blocks(u32),
    /// Time duration between checkpoints.
    Duration(Duration),
}

/// Message for controlling the background checkpoint loop.
#[derive(Debug)]
pub enum CheckpointLoopCommand {
    /// Submit a checkpoint immediately.
    SubmitNow,
    /// Mark that changes have occurred for a bucket.
    MarkDirty(BucketId),
    /// Pause the checkpoint loop.
    Pause,
    /// Resume the checkpoint loop.
    Resume,
    /// Stop the checkpoint loop.
    Stop,
}

/// Status of a bucket in the checkpoint loop.
#[derive(Clone, Debug, Default)]
pub struct BucketCheckpointStatus {
    /// Whether the bucket has pending changes.
    pub dirty: bool,
    /// Last successful checkpoint time.
    pub last_checkpoint: Option<Instant>,
    /// Last checkpoint result.
    pub last_result: Option<CheckpointResult>,
    /// Number of consecutive failures.
    pub consecutive_failures: u32,
}

/// Handle for controlling a running checkpoint loop.
pub struct CheckpointLoopHandle {
    /// Channel for sending commands to the loop.
    command_tx: mpsc::Sender<CheckpointLoopCommand>,
    /// Flag indicating if the loop is running.
    running: Arc<AtomicBool>,
    /// Handle to the background task.
    task_handle: Option<tokio::task::JoinHandle<()>>,
}

impl CheckpointLoopHandle {
    /// Create a new handle.
    fn new(
        command_tx: mpsc::Sender<CheckpointLoopCommand>,
        running: Arc<AtomicBool>,
        task_handle: tokio::task::JoinHandle<()>,
    ) -> Self {
        Self {
            command_tx,
            running,
            task_handle: Some(task_handle),
        }
    }

    /// Check if the loop is still running.
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Request immediate checkpoint submission.
    pub async fn submit_now(&self) -> Result<(), ClientError> {
        self.command_tx
            .send(CheckpointLoopCommand::SubmitNow)
            .await
            .map_err(|_| ClientError::Chain("Checkpoint loop not running".to_string()))
    }

    /// Mark a bucket as dirty (has pending changes).
    pub async fn mark_dirty(&self, bucket_id: BucketId) -> Result<(), ClientError> {
        self.command_tx
            .send(CheckpointLoopCommand::MarkDirty(bucket_id))
            .await
            .map_err(|_| ClientError::Chain("Checkpoint loop not running".to_string()))
    }

    /// Pause the checkpoint loop.
    pub async fn pause(&self) -> Result<(), ClientError> {
        self.command_tx
            .send(CheckpointLoopCommand::Pause)
            .await
            .map_err(|_| ClientError::Chain("Checkpoint loop not running".to_string()))
    }

    /// Resume the checkpoint loop.
    pub async fn resume(&self) -> Result<(), ClientError> {
        self.command_tx
            .send(CheckpointLoopCommand::Resume)
            .await
            .map_err(|_| ClientError::Chain("Checkpoint loop not running".to_string()))
    }

    /// Stop the checkpoint loop.
    pub async fn stop(&mut self) -> Result<(), ClientError> {
        let _ = self.command_tx.send(CheckpointLoopCommand::Stop).await;
        self.running.store(false, Ordering::SeqCst);

        if let Some(handle) = self.task_handle.take() {
            let _ = handle.await;
        }
        Ok(())
    }
}

/// Callback type for checkpoint completion events.
pub type CheckpointCallback = Arc<dyn Fn(BucketId, &CheckpointResult) + Send + Sync>;

// ============================================================================
// Metrics Types
// ============================================================================

/// Metrics for checkpoint operations.
#[derive(Clone, Debug, Default)]
pub struct CheckpointMetrics {
    /// Total checkpoints attempted.
    pub total_attempts: u64,
    /// Successful checkpoints submitted.
    pub successful_submissions: u64,
    /// Checkpoints failed due to insufficient consensus.
    pub insufficient_consensus_count: u64,
    /// Checkpoints failed due to unreachable providers.
    pub unreachable_failures: u64,
    /// Checkpoints failed due to transaction errors.
    pub transaction_failures: u64,
    /// Total providers queried.
    pub providers_queried: u64,
    /// Successful provider queries.
    pub providers_responded: u64,
    /// Average checkpoint submission time (ms).
    pub avg_submission_time_ms: u64,
    /// Last checkpoint timestamp.
    pub last_checkpoint_time: Option<Instant>,
    /// Rolling average of consensus rate (0.0 - 1.0).
    pub avg_consensus_rate: f64,
}

impl CheckpointMetrics {
    /// Record a checkpoint attempt result.
    pub fn record_attempt(&mut self, result: &CheckpointResult, duration_ms: u64) {
        self.total_attempts += 1;
        self.last_checkpoint_time = Some(Instant::now());

        match result {
            CheckpointResult::Submitted { signers, .. } => {
                self.successful_submissions += 1;
                // Update rolling average submission time (after incrementing count)
                let n = self.successful_submissions;
                self.avg_submission_time_ms =
                    (self.avg_submission_time_ms * (n - 1) + duration_ms) / n;
                self.providers_responded += signers.len() as u64;
            }
            CheckpointResult::InsufficientConsensus { agreeing, .. } => {
                self.insufficient_consensus_count += 1;
                self.providers_responded += *agreeing as u64;
            }
            CheckpointResult::ProvidersUnreachable { providers } => {
                self.unreachable_failures += 1;
                // These providers didn't respond
                self.providers_queried += providers.len() as u64;
            }
            CheckpointResult::NoProviders | CheckpointResult::UpToDate => {}
            CheckpointResult::TransactionFailed { .. }
            | CheckpointResult::MissingConsistencyProof => {
                self.transaction_failures += 1;
            }
        }
    }

    /// Calculate success rate.
    pub fn success_rate(&self) -> f64 {
        if self.total_attempts == 0 {
            1.0
        } else {
            self.successful_submissions as f64 / self.total_attempts as f64
        }
    }

    /// Calculate provider response rate.
    pub fn provider_response_rate(&self) -> f64 {
        if self.providers_queried == 0 {
            1.0
        } else {
            self.providers_responded as f64 / self.providers_queried as f64
        }
    }
}

/// Result of attempting to submit a checkpoint.
#[derive(Clone, Debug)]
pub enum CheckpointResult {
    /// Checkpoint submitted successfully.
    Submitted {
        /// Block hash where the transaction was included.
        block_hash: H256,
        /// Providers whose signatures were included.
        signers: Vec<AccountId32>,
    },
    /// Not enough providers agreed (below threshold).
    InsufficientConsensus {
        /// Number of agreeing providers.
        agreeing: usize,
        /// Number required to meet threshold.
        required: usize,
        /// Providers with different data.
        disagreements: Vec<(AccountId32, H256)>,
    },
    /// All providers were unreachable.
    ProvidersUnreachable {
        /// List of unreachable providers.
        providers: Vec<AccountId32>,
    },
    /// No providers found for this bucket.
    NoProviders,
    /// The providers' commitment is the on-chain snapshot's or behind it, so
    /// a checkpoint would not change the bucket. Nothing was submitted.
    UpToDate,
    /// The commitment appends to a snapshot with leaves, and no agreeing
    /// provider returned a consistency proof from the snapshot that
    /// verifies. Nothing was submitted.
    MissingConsistencyProof,
    /// Transaction submission failed.
    TransactionFailed {
        /// Error message.
        error: String,
    },
}

// ============================================================================
// Checkpoint Manager
// ============================================================================

/// Manages checkpoint collection and submission for buckets.
///
/// The CheckpointManager handles:
/// - Discovering providers from on-chain state or configured endpoints
/// - Collecting commitments from multiple providers in parallel
/// - Verifying consensus (majority agreement)
/// - Submitting checkpoint transactions on-chain
/// - Tracking provider health over time
pub struct CheckpointManager {
    /// Configuration.
    config: CheckpointConfig,
    /// Substrate client for chain interactions.
    chain_client: SubstrateClient,
    /// HTTP client for provider communication.
    http_client: reqwest::Client,
    /// Manually configured provider endpoints.
    provider_endpoints: Vec<String>,
    /// Cached provider info per bucket.
    provider_cache: Arc<RwLock<HashMap<BucketId, CachedProviders>>>,
    /// Provider health history tracking.
    health_history: Arc<RwLock<HashMap<AccountId32, ProviderHealthHistory>>>,
    /// Metrics tracking.
    metrics: Arc<RwLock<CheckpointMetrics>>,
}

/// Cached provider information with TTL.
struct CachedProviders {
    providers: Vec<ProviderInfo>,
    cached_at: Instant,
}

impl CheckpointManager {
    /// Create a new CheckpointManager.
    ///
    /// # Arguments
    /// * `chain_endpoint` - WebSocket endpoint for the parachain
    /// * `config` - Configuration options
    pub async fn new(chain_endpoint: &str, config: CheckpointConfig) -> Result<Self, ClientError> {
        let chain_client = SubstrateClient::connect(chain_endpoint).await?;

        Ok(Self {
            config,
            chain_client,
            http_client: reqwest::Client::new(),
            provider_endpoints: Vec::new(),
            provider_cache: Arc::new(RwLock::new(HashMap::new())),
            health_history: Arc::new(RwLock::new(HashMap::new())),
            metrics: Arc::new(RwLock::new(CheckpointMetrics::default())),
        })
    }

    /// Create with an existing SubstrateClient (for sharing connections).
    pub fn with_chain_client(chain_client: SubstrateClient, config: CheckpointConfig) -> Self {
        Self {
            config,
            chain_client,
            http_client: reqwest::Client::new(),
            provider_endpoints: Vec::new(),
            provider_cache: Arc::new(RwLock::new(HashMap::new())),
            health_history: Arc::new(RwLock::new(HashMap::new())),
            metrics: Arc::new(RwLock::new(CheckpointMetrics::default())),
        }
    }

    /// Add a provider endpoint for commitment collection.
    pub fn with_provider(mut self, endpoint: &str) -> Self {
        self.provider_endpoints.push(endpoint.to_string());
        self
    }

    /// Add multiple provider endpoints.
    pub fn with_providers(mut self, endpoints: Vec<String>) -> Self {
        self.provider_endpoints.extend(endpoints);
        self
    }

    /// Set the signer for submitting transactions.
    pub fn with_signer(mut self, signer: crate::Signer) -> Self {
        self.chain_client = self.chain_client.with_signer(signer);
        self
    }

    // ========================================================================
    // Provider Discovery
    // ========================================================================

    /// Get providers for a bucket.
    ///
    /// First checks cache, then manual endpoints, then discovers from chain state.
    pub async fn get_providers(
        &self,
        bucket_id: BucketId,
    ) -> Result<Vec<ProviderInfo>, ClientError> {
        // Check cache first
        {
            let cache = self.provider_cache.read().await;
            if let Some(cached) = cache.get(&bucket_id) {
                if cached.cached_at.elapsed() < self.config.provider_cache_ttl {
                    return Ok(cached.providers.clone());
                }
            }
        }

        // If we have manually configured endpoints, use those. Their accounts
        // must come from the nodes themselves: the checkpoint extrinsic pairs
        // each signature with an account and the pallet rejects any signer that
        // is not in the bucket's snapshot.
        if !self.provider_endpoints.is_empty() {
            let ids = futures::future::join_all(
                self.provider_endpoints
                    .iter()
                    .map(|endpoint| crate::ProviderClient::fetch_provider_id(endpoint)),
            )
            .await;

            let mut providers = Vec::new();
            for (endpoint, id) in self.provider_endpoints.iter().zip(ids) {
                match id {
                    Ok(account_id) => providers.push(ProviderInfo {
                        account_id,
                        endpoint: endpoint.clone(),
                        public_key: Vec::new(),
                        last_seen: None,
                        status: ProviderStatus::Unknown,
                    }),
                    Err(e) => tracing::warn!(
                        "Skipping provider {endpoint}: could not read its account from /info: {e}"
                    ),
                }
            }

            if providers.is_empty() {
                return Err(ClientError::Chain(
                    "No configured provider endpoint reported a usable account id".to_string(),
                ));
            }

            // Update cache
            self.update_provider_cache(bucket_id, providers.clone())
                .await;
            return Ok(providers);
        }

        // Otherwise discover from chain
        let providers = self.discover_providers_from_chain(bucket_id).await?;

        // Update cache
        self.update_provider_cache(bucket_id, providers.clone())
            .await;

        Ok(providers)
    }

    /// Discover providers for a bucket from on-chain state.
    ///
    /// This queries:
    /// 1. `StorageProvider.Buckets(bucket_id)` - to get the list of primary providers
    /// 2. `StorageProvider.Providers(account_id)` - for each provider to get endpoint info
    pub async fn discover_providers_from_chain(
        &self,
        bucket_id: BucketId,
    ) -> Result<Vec<ProviderInfo>, ClientError> {
        let at = self.chain_client.at_current_block().await?;

        let bucket = fetch_bucket(&at, bucket_id)
            .await?
            .ok_or_else(|| ClientError::Chain(format!("Bucket {bucket_id} not found")))?;

        let provider_accounts: Vec<AccountId32> = convert::unbounded(bucket.primary_providers)
            .iter()
            .map(convert::to_sp_account)
            .collect();

        if provider_accounts.is_empty() {
            return Err(ClientError::Chain(format!(
                "No primary providers found for bucket {bucket_id}"
            )));
        }

        // Read every provider at the same block, validating the address once.
        let entry = at
            .storage()
            .entry(api::storage().storage_provider().providers())
            .map_err(|e| ClientError::Chain(format!("Failed to prepare provider query: {e}")))?;

        let mut providers = Vec::new();
        for account_id in provider_accounts {
            // A provider that is unreadable or unreachable still belongs in the
            // list, flagged Unknown, so callers see the full membership.
            let mut info = ProviderInfo {
                account_id: account_id.clone(),
                endpoint: String::new(),
                public_key: Vec::new(),
                last_seen: None,
                status: ProviderStatus::Unknown,
            };

            if let Ok(Some(value)) = entry
                .try_fetch((convert::to_subxt_account(&account_id),))
                .await
            {
                if let Ok(registration) = value.decode() {
                    match Self::parse_multiaddr_to_http(&convert::unbounded(registration.multiaddr))
                    {
                        Ok(endpoint) => {
                            info.endpoint = endpoint;
                            info.public_key = convert::unbounded(registration.public_key);
                        }
                        Err(e) => {
                            tracing::warn!("Provider {account_id} has an unusable multiaddr: {e}")
                        }
                    }
                }
            }

            providers.push(info);
        }

        Ok(providers)
    }

    /// Parse a libp2p multiaddr to an HTTP(S) base URL.
    ///
    /// Handles the two forms the provider node registers on chain:
    /// - `/ip4/<host>/tcp/<port>` (also `ip6`/`dns4`/`dns6`/`dns`)
    ///   → `http://<host>:<port>`
    /// - `/dns4/<host>/tcp/443/tls/http/http-path/<path>`
    ///   → `https://<host>/<path>`
    ///
    /// A `tls` (or `https`/`wss`) segment selects `https`; the default port for
    /// the scheme (`443` https, `80` http) is elided; an `http-path/<segment>`
    /// appends a percent-decoded path; `ip6` hosts are bracketed.
    ///
    /// Deliberately narrow: it covers the addresses this system writes, not the
    /// full multiaddr grammar (a bare `tcp/443` stays http, a trailing
    /// `/p2p/...` is ignored), so it is not a drop-in match for the TS side.
    fn parse_multiaddr_to_http(multiaddr_bytes: &[u8]) -> Result<String, ClientError> {
        /// Minimal percent-decoder for `http-path` segments (`%XX`).
        fn percent_decode(s: &str) -> String {
            let bytes = s.as_bytes();
            let mut out = Vec::with_capacity(bytes.len());
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'%' && i + 2 < bytes.len() {
                    if let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                        out.push(b);
                        i += 3;
                        continue;
                    }
                }
                out.push(bytes[i]);
                i += 1;
            }
            String::from_utf8_lossy(&out).into_owned()
        }

        let multiaddr_str = String::from_utf8(multiaddr_bytes.to_vec())
            .map_err(|e| ClientError::Chain(format!("Invalid multiaddr encoding: {e}")))?;

        let parts: Vec<&str> = multiaddr_str.split('/').filter(|s| !s.is_empty()).collect();

        // Minimum shape is `<proto>/<host>/tcp/<port>`.
        if parts.len() < 4 {
            return Err(ClientError::Chain(format!(
                "Invalid multiaddr format: {multiaddr_str}"
            )));
        }

        let host = match parts[0] {
            "ip4" | "dns4" | "dns6" | "dns" => parts[1].to_string(),
            "ip6" => format!("[{}]", parts[1]),
            other => {
                return Err(ClientError::Chain(format!(
                    "Unsupported multiaddr protocol: {other}"
                )));
            }
        };

        if parts[2] != "tcp" {
            return Err(ClientError::Chain(format!(
                "Unsupported multiaddr transport: {}",
                parts[2]
            )));
        }
        let port: u16 = parts[3]
            .parse()
            .map_err(|_| ClientError::Chain(format!("Invalid multiaddr port: {}", parts[3])))?;

        // Segments after `tcp/<port>` select the scheme and an optional path.
        let rest = &parts[4..];
        let tls = rest.iter().any(|p| matches!(*p, "tls" | "https" | "wss"));
        let scheme = if tls { "https" } else { "http" };

        let path = match rest.iter().position(|p| *p == "http-path") {
            Some(idx) => {
                let raw = rest.get(idx + 1).ok_or_else(|| {
                    ClientError::Chain("Missing value for http-path in multiaddr".to_string())
                })?;
                format!("/{}", percent_decode(raw).trim_start_matches('/'))
            }
            None => String::new(),
        };

        let default_port = if tls { 443 } else { 80 };
        let port_suffix = if port == default_port {
            String::new()
        } else {
            format!(":{port}")
        };
        Ok(format!("{scheme}://{host}{port_suffix}{path}"))
    }

    /// Update the provider cache.
    async fn update_provider_cache(&self, bucket_id: BucketId, providers: Vec<ProviderInfo>) {
        let mut cache = self.provider_cache.write().await;
        cache.insert(
            bucket_id,
            CachedProviders {
                providers,
                cached_at: Instant::now(),
            },
        );
    }

    // ========================================================================
    // Commitment Collection
    // ========================================================================

    /// Collect commitments from all providers for a bucket.
    ///
    /// Responses that cannot be part of a checkpoint (unusable signature,
    /// unparsable root, a range that regresses below the on-chain snapshot)
    /// are dropped rather than allowed to spoil the batch.
    pub async fn collect_commitments(
        &self,
        bucket_id: BucketId,
    ) -> Result<CommitmentCollection, ClientError> {
        // Get providers
        let providers = self.get_providers(bucket_id).await?;

        if providers.is_empty() {
            return Err(ClientError::Chain(format!(
                "No providers found for bucket {bucket_id}"
            )));
        }

        let at = self
            .chain_client
            .api()
            .at_current_block()
            .await
            .map_err(|e| ClientError::Chain(format!("Failed to read chain state: {e}")))?;
        let snapshot = fetch_snapshot(&at, bucket_id).await?;

        // Query all providers in parallel. `GET /checkpoint-signature` names
        // the provider's agreement on the bucket; a provider without one has
        // no commitment to sign.
        let at_block = &at;
        let snapshot_ref = snapshot.as_ref();
        let provider_commitment_futures: Vec<_> = providers
            .iter()
            .map(|p| async move {
                let agreement_id = fetch_agreement_id(at_block, bucket_id, &p.account_id)
                    .await?
                    .ok_or_else(|| {
                        ClientError::Chain(format!(
                            "Provider {} has no agreement on bucket {bucket_id}",
                            p.account_id
                        ))
                    })?;
                self.query_provider_commitment(p, bucket_id, agreement_id, snapshot_ref)
                    .await
            })
            .collect();

        let provider_commitment_results =
            futures::future::join_all(provider_commitment_futures).await;

        // Categorize results by MMR root, keeping only usable responses
        let mut commitments_by_root: HashMap<
            H256,
            Vec<(AccountId32, CheckpointSignatureResponse)>,
        > = HashMap::new();
        let mut unreachable = Vec::new();

        for (provider, provider_commitment_result) in
            providers.iter().zip(provider_commitment_results)
        {
            let account = provider.account_id.clone();
            let Ok(commitment) = provider_commitment_result else {
                unreachable.push(account);
                continue;
            };

            if Self::commitment_within_floor(
                bucket_id,
                &account,
                &commitment.commitment(),
                snapshot.as_ref(),
            ) {
                commitments_by_root
                    .entry(commitment.mmr_root)
                    .or_default()
                    .push((account, commitment));
            } else {
                // An unusable response is no better than no response: the
                // provider contributes nothing this round.
                unreachable.push(account);
            }
        }

        // Find majority consensus
        let (majority_root, agreeing) = commitments_by_root
            .iter()
            .max_by_key(|(_, v)| v.len())
            .map(|(root, v)| (*root, (*v).clone()))
            .unwrap_or_else(|| (H256::zero(), Vec::new()));

        // Build disagreeing list
        let disagreeing: Vec<_> = commitments_by_root
            .iter()
            .filter(|(root, _)| **root != majority_root)
            .flat_map(|(root, providers)| {
                providers
                    .iter()
                    .map(|(id, _)| (id.clone(), *root))
                    .collect::<Vec<_>>()
            })
            .collect();

        let signatures: Vec<_> = agreeing
            .iter()
            .map(|(id, valid)| {
                let [signed] = &valid.provider_signatures;
                (id.clone(), signed.signature.clone())
            })
            .collect();

        let (start_seq, leaf_count) = agreeing
            .first()
            .map(|(_, valid)| (valid.start_seq, valid.leaf_count))
            .unwrap_or((0, 0));

        let mut collection = CommitmentCollection {
            bucket_id,
            mmr_root: majority_root,
            start_seq,
            leaf_count,
            signatures,
            agreeing_providers: agreeing.iter().map(|(id, _)| id.clone()).collect(),
            disagreeing_providers: disagreeing,
            unreachable_providers: unreachable,
            snapshot,
            consistency_proof: None,
        };
        if let (true, Some(snapshot)) = (collection.needs_consistency_proof(), snapshot) {
            collection.consistency_proof = Self::verified_consistency_proof(
                agreeing.into_iter().map(|(_, response)| response),
                &snapshot,
                &collection.commitment(),
            );
        }
        Ok(collection)
    }

    /// Whether a provider's non-success answer may change on a retry: a
    /// server error, `408` or `429`. Any other client error repeats.
    fn retryable(status: reqwest::StatusCode) -> bool {
        !status.is_client_error()
            || matches!(
                status,
                reqwest::StatusCode::REQUEST_TIMEOUT | reqwest::StatusCode::TOO_MANY_REQUESTS
            )
    }

    /// Whether a provider's error body says it is behind the snapshot named
    /// in `prev_*` (`prev_out_of_range`).
    fn behind_snapshot(body: &serde_json::Value) -> bool {
        body["error"] == "prev_out_of_range"
    }

    /// The first proof among `responses` that shows the MMR of `snapshot` is
    /// a prefix of the MMR of `majority`.
    fn verified_consistency_proof(
        responses: impl IntoIterator<Item = CheckpointSignatureResponse>,
        snapshot: &Commitment,
        majority: &Commitment,
    ) -> Option<MmrConsistencyProof> {
        responses.into_iter().find_map(|response| {
            response
                .consistency_proof
                .filter(|proof| verify_consistency_proof(proof, snapshot, majority))
        })
    }

    /// Whether a provider response may take part in a checkpoint: `false`
    /// (with a warning) when its range sits behind the on-chain snapshot. A
    /// response with the snapshot's range is usable: it makes the result
    /// `UpToDate`, not a failure.
    ///
    /// Root and signature arrived already typed — an undecodable value fails
    /// the provider's HTTP round at deserialization — so this floor check is
    /// the only rejection left before consensus.
    fn commitment_within_floor(
        bucket_id: BucketId,
        account: &AccountId32,
        reported: &Commitment,
        snapshot: Option<&Commitment>,
    ) -> bool {
        let Some(snapshot) = snapshot else {
            return true;
        };
        let same_range =
            reported.start_seq == snapshot.start_seq && reported.leaf_count == snapshot.leaf_count;
        if reported.moves_forward_from(snapshot) || same_range {
            return true;
        }
        tracing::warn!(
            "Bucket {bucket_id}: provider {account} reported range (start_seq={}, \
             leaf_count={}) behind the on-chain snapshot (start_seq={}, leaf_count={})",
            reported.start_seq,
            reported.leaf_count,
            snapshot.start_seq,
            snapshot.leaf_count
        );
        false
    }

    /// Query a single provider for its signed commitment with health
    /// tracking. With `snapshot`, the response also contains the proof that
    /// the snapshot's MMR is a prefix of the provider's, when the provider's
    /// commitment appends to it.
    async fn query_provider_commitment(
        &self,
        provider: &ProviderInfo,
        bucket_id: BucketId,
        agreement_id: AgreementId,
        snapshot: Option<&Commitment>,
    ) -> Result<CheckpointSignatureResponse, ClientError> {
        let mut retries = 0;
        let mut delay = self.config.retry_delay;
        let start = Instant::now();

        loop {
            let mut url = format!(
                "{}/checkpoint-signature?bucket_id={bucket_id}&agreement_id={}",
                provider.endpoint, agreement_id.0
            );
            if let Some(snapshot) = snapshot {
                url.push_str(&format!(
                    "&prev_start_seq={}&prev_leaf_count={}",
                    snapshot.start_seq, snapshot.leaf_count
                ));
            }

            // `GET /checkpoint-signature` is Reader-gated on private buckets; sign when
            // a signer is configured (public buckets serve it anonymously, so
            // a signer-less manager still works there). Rebuilt per attempt so
            // the timestamp stays inside the provider's skew window.
            let mut req = self.http_client.get(&url);
            if let Ok(signer) = self.chain_client.signer() {
                req = req.header("Authorization", signer.auth_header("GET", bucket_id));
            }

            let result = tokio::time::timeout(self.config.provider_timeout, req.send()).await;

            match result {
                Ok(Ok(response)) => {
                    if response.status().is_success() {
                        let response_time_ms = start.elapsed().as_millis() as u64;

                        match response.json::<CheckpointSignatureResponse>().await {
                            Ok(commitment) => {
                                // Record success
                                self.record_provider_success(
                                    &provider.account_id,
                                    response_time_ms,
                                )
                                .await;
                                return Ok(commitment);
                            }
                            Err(e) => {
                                let error = format!("JSON parse error: {e}");
                                self.record_provider_failure(&provider.account_id, error.clone())
                                    .await;
                                return Err(ClientError::Serialization(error));
                            }
                        }
                    } else {
                        let status = response.status();
                        let error = ClientError::HttpStatus {
                            request: "GET /checkpoint-signature",
                            status: status.as_u16(),
                        };
                        // A provider behind the snapshot takes no part in
                        // this round, as for a response behind the floor, and
                        // that is no health failure.
                        if !Self::retryable(status) {
                            let body: serde_json::Value = response.json().await.unwrap_or_default();
                            if Self::behind_snapshot(&body) {
                                tracing::warn!(
                                    "Bucket {bucket_id}: provider {} is behind the on-chain snapshot",
                                    provider.account_id
                                );
                            } else {
                                self.record_provider_failure(
                                    &provider.account_id,
                                    error.to_string(),
                                )
                                .await;
                            }
                            return Err(error);
                        }
                        if retries < self.config.max_retries {
                            retries += 1;
                            tokio::time::sleep(delay).await;
                            delay *= 2;
                            continue;
                        }
                        self.record_provider_failure(&provider.account_id, error.to_string())
                            .await;
                        return Err(error);
                    }
                }
                Ok(Err(e)) => {
                    if retries < self.config.max_retries {
                        retries += 1;
                        tokio::time::sleep(delay).await;
                        delay *= 2;
                        continue;
                    }
                    let error = ClientError::Http(e);
                    self.record_provider_failure(&provider.account_id, error.to_string())
                        .await;
                    return Err(error);
                }
                Err(_) => {
                    if retries < self.config.max_retries {
                        retries += 1;
                        tokio::time::sleep(delay).await;
                        delay *= 2;
                        continue;
                    }
                    let error = ClientError::ProviderUnavailable(format!(
                        "{} did not answer GET /checkpoint-signature within {:?}",
                        provider.endpoint, self.config.provider_timeout
                    ));
                    self.record_provider_failure(&provider.account_id, error.to_string())
                        .await;
                    return Err(error);
                }
            }
        }
    }

    // ========================================================================
    // Checkpoint Submission
    // ========================================================================

    /// Submit a checkpoint for a bucket.
    ///
    /// This collects commitments, verifies consensus, and submits on-chain.
    pub async fn submit_checkpoint(&self, bucket_id: BucketId) -> CheckpointResult {
        // Collect commitments
        let collection = match self.collect_commitments(bucket_id).await {
            Ok(c) => c,
            Err(e) => {
                return CheckpointResult::TransactionFailed {
                    error: e.to_string(),
                }
            }
        };

        // Check if all providers unreachable
        if collection.agreeing_providers.is_empty() {
            if collection.unreachable_providers.is_empty() {
                return CheckpointResult::NoProviders;
            }
            return CheckpointResult::ProvidersUnreachable {
                providers: collection.unreachable_providers,
            };
        }

        // Calculate total and required providers
        let total_providers = collection.agreeing_providers.len()
            + collection.disagreeing_providers.len()
            + collection.unreachable_providers.len();

        let required = (total_providers as f64 * self.config.consensus_threshold_percent as f64
            / 100.0)
            .ceil() as usize;

        // Check consensus threshold
        if collection.agreeing_providers.len() < required {
            return CheckpointResult::InsufficientConsensus {
                agreeing: collection.agreeing_providers.len(),
                required,
                disagreements: collection.disagreeing_providers,
            };
        }

        if !collection.advances_snapshot() {
            return CheckpointResult::UpToDate;
        }
        if collection.missing_consistency_proof() {
            return CheckpointResult::MissingConsistencyProof;
        }

        // Submit on-chain
        match self.submit_commitment_onchain(&collection).await {
            Ok(block_hash) => CheckpointResult::Submitted {
                block_hash,
                signers: collection.agreeing_providers,
            },
            Err(e) => CheckpointResult::TransactionFailed {
                error: e.to_string(),
            },
        }
    }

    /// Submit the commitment transaction on-chain via the `checkpoint`
    /// extrinsic.
    ///
    /// Providers excluded from this batch can be appended later via the
    /// pallet's `extend_checkpoint`, which verifies late signatures against the
    /// payload reconstructed from the stored snapshot's commitment (this SDK
    /// does not expose that extrinsic yet).
    async fn submit_commitment_onchain(
        &self,
        collection: &CommitmentCollection,
    ) -> Result<H256, ClientError> {
        let tx = extrinsics::checkpoint(
            collection.bucket_id,
            collection.commitment(),
            collection.consistency_proof.as_ref(),
            &collection.signatures,
        );

        // Submit and wait for finalization
        self.chain_client.submit(&tx).await?;

        // Return a success hash (we can't easily get block hash from events in this subxt version)
        Ok(collection.mmr_root)
    }

    // ========================================================================
    // Helpers
    // ========================================================================

    /// Invalidate the provider cache for a bucket.
    pub async fn invalidate_cache(&self, bucket_id: BucketId) {
        let mut cache = self.provider_cache.write().await;
        cache.remove(&bucket_id);
    }

    /// Get the current provider health status.
    pub async fn get_provider_status(
        &self,
        bucket_id: BucketId,
    ) -> Result<Vec<(AccountId32, ProviderStatus)>, ClientError> {
        let providers = self.get_providers(bucket_id).await?;

        let mut status = Vec::new();
        for provider in providers {
            // Do a quick health check
            let health_result = self.check_provider_health(&provider).await;
            let provider_status = match health_result {
                Ok(_) => ProviderStatus::Healthy,
                Err(e) => ProviderStatus::Degraded {
                    last_error: e.to_string(),
                },
            };
            status.push((provider.account_id, provider_status));
        }

        Ok(status)
    }

    /// Check if a provider is healthy.
    async fn check_provider_health(&self, provider: &ProviderInfo) -> Result<(), ClientError> {
        let url = format!("{}/health", provider.endpoint);

        let start = Instant::now();
        let result = tokio::time::timeout(Duration::from_secs(5), async {
            self.http_client.get(&url).send().await
        })
        .await;

        let response_time_ms = start.elapsed().as_millis() as u64;

        match result {
            Ok(Ok(response)) if response.status().is_success() => {
                // Record success
                self.record_provider_success(&provider.account_id, response_time_ms)
                    .await;
                Ok(())
            }
            Ok(Ok(response)) => {
                let error = ClientError::HttpStatus {
                    request: "GET /health",
                    status: response.status().as_u16(),
                };
                self.record_provider_failure(&provider.account_id, error.to_string())
                    .await;
                Err(error)
            }
            Ok(Err(e)) => {
                let error = ClientError::Http(e);
                self.record_provider_failure(&provider.account_id, error.to_string())
                    .await;
                Err(error)
            }
            Err(_) => {
                let error = ClientError::ProviderUnavailable(format!(
                    "{} did not answer GET /health within 5s",
                    provider.endpoint
                ));
                self.record_provider_failure(&provider.account_id, error.to_string())
                    .await;
                Err(error)
            }
        }
    }

    // ========================================================================
    // Health Tracking
    // ========================================================================

    /// Record a successful provider interaction.
    async fn record_provider_success(&self, account_id: &AccountId32, response_time_ms: u64) {
        let mut history = self.health_history.write().await;
        let entry = history
            .entry(account_id.clone())
            .or_insert_with(|| ProviderHealthHistory::new(account_id.clone()));
        entry.record_success(response_time_ms);
    }

    /// Record a failed provider interaction.
    async fn record_provider_failure(&self, account_id: &AccountId32, error: String) {
        let mut history = self.health_history.write().await;
        let entry = history
            .entry(account_id.clone())
            .or_insert_with(|| ProviderHealthHistory::new(account_id.clone()));
        entry.record_failure(error);
    }

    /// Get health history for a specific provider.
    pub async fn get_health_history(
        &self,
        account_id: &AccountId32,
    ) -> Option<ProviderHealthHistory> {
        let history = self.health_history.read().await;
        history.get(account_id).cloned()
    }

    /// Get health history for all known providers.
    pub async fn get_all_health_history(&self) -> Vec<ProviderHealthHistory> {
        let history = self.health_history.read().await;
        history.values().cloned().collect()
    }

    /// Get providers sorted by health (healthiest first).
    pub async fn get_providers_by_health(
        &self,
        bucket_id: BucketId,
    ) -> Result<Vec<ProviderInfo>, ClientError> {
        let providers = self.get_providers(bucket_id).await?;
        let history = self.health_history.read().await;

        let mut scored_providers: Vec<_> = providers
            .into_iter()
            .map(|p| {
                let score = history
                    .get(&p.account_id)
                    .map(|h| h.success_rate())
                    .unwrap_or(0.5); // Unknown providers get neutral score
                (p, score)
            })
            .collect();

        // Sort by score descending (healthiest first)
        scored_providers.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

        Ok(scored_providers.into_iter().map(|(p, _)| p).collect())
    }

    /// Check if a bucket has enough healthy providers to meet consensus.
    pub async fn has_enough_healthy_providers(
        &self,
        bucket_id: BucketId,
    ) -> Result<bool, ClientError> {
        let providers = self.get_providers(bucket_id).await?;
        let history = self.health_history.read().await;

        let healthy_count = providers
            .iter()
            .filter(|p| {
                history
                    .get(&p.account_id)
                    .map(|h| h.is_healthy())
                    .unwrap_or(true) // Unknown is considered potentially healthy
            })
            .count();

        let total = providers.len();
        let required =
            (total as f64 * self.config.consensus_threshold_percent as f64 / 100.0).ceil() as usize;

        Ok(healthy_count >= required)
    }

    // ========================================================================
    // Metrics & Monitoring (Phase 3)
    // ========================================================================

    /// Get a snapshot of current checkpoint metrics.
    pub async fn get_metrics(&self) -> CheckpointMetrics {
        self.metrics.read().await.clone()
    }

    /// Reset all metrics to zero.
    pub async fn reset_metrics(&self) {
        *self.metrics.write().await = CheckpointMetrics::default();
    }

    /// Record a checkpoint result in metrics.
    ///
    /// Called automatically by submit_checkpoint, but can also be called
    /// manually if integrating with custom checkpoint logic.
    pub async fn record_checkpoint_metrics(&self, result: &CheckpointResult, duration_ms: u64) {
        self.metrics
            .write()
            .await
            .record_attempt(result, duration_ms);
    }

    // ========================================================================
    // Background Checkpoint Loop
    // ========================================================================

    /// Start a background checkpoint loop for a bucket.
    ///
    /// The loop runs in a background task and periodically submits checkpoints
    /// according to the batched configuration. It respects dirty flags and
    /// handles failures gracefully.
    ///
    /// # Arguments
    ///
    /// * `bucket_id` - The bucket to checkpoint
    /// * `batched_config` - Configuration for the batched loop
    /// * `callback` - Optional callback invoked after each checkpoint attempt
    ///
    /// # Returns
    ///
    /// A `CheckpointLoopHandle` for controlling the background loop.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let handle = manager.start_checkpoint_loop(
    ///     bucket_id,
    ///     BatchedCheckpointConfig::default(),
    ///     Some(Arc::new(|bucket_id, result| {
    ///         println!("Checkpoint for bucket {}: {:?}", bucket_id, result);
    ///     })),
    /// ).await?;
    ///
    /// // Mark changes
    /// handle.mark_dirty(bucket_id).await?;
    ///
    /// // Stop when done
    /// handle.stop().await?;
    /// ```
    pub async fn start_checkpoint_loop(
        self: Arc<Self>,
        bucket_id: BucketId,
        batched_config: BatchedCheckpointConfig,
        callback: Option<CheckpointCallback>,
    ) -> Result<CheckpointLoopHandle, ClientError> {
        let (command_tx, command_rx) = mpsc::channel::<CheckpointLoopCommand>(32);
        let running = Arc::new(AtomicBool::new(true));
        let running_clone = running.clone();
        let manager = self.clone();

        let task_handle = tokio::spawn(async move {
            manager
                .run_checkpoint_loop(
                    bucket_id,
                    batched_config,
                    command_rx,
                    running_clone,
                    callback,
                )
                .await;
        });

        Ok(CheckpointLoopHandle::new(command_tx, running, task_handle))
    }

    /// Internal loop implementation.
    async fn run_checkpoint_loop(
        &self,
        bucket_id: BucketId,
        config: BatchedCheckpointConfig,
        mut command_rx: mpsc::Receiver<CheckpointLoopCommand>,
        running: Arc<AtomicBool>,
        callback: Option<CheckpointCallback>,
    ) {
        let mut status = BucketCheckpointStatus::default();
        let mut paused = false;

        // Calculate interval duration
        let interval_duration = match config.interval {
            BatchedInterval::Duration(d) => d,
            BatchedInterval::Blocks(blocks) => {
                // Assume ~6 second block time
                Duration::from_secs(blocks as u64 * 6)
            }
        };

        let mut interval = tokio::time::interval(interval_duration);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                // Check for commands
                cmd = command_rx.recv() => {
                    match cmd {
                        Some(CheckpointLoopCommand::SubmitNow) => {
                            // Submit immediately
                            self.execute_checkpoint(
                                bucket_id,
                                &config,
                                &mut status,
                                &callback,
                            ).await;
                        }
                        Some(CheckpointLoopCommand::MarkDirty(bid)) => {
                            if bid == bucket_id {
                                status.dirty = true;
                            }
                        }
                        Some(CheckpointLoopCommand::Pause) => {
                            paused = true;
                        }
                        Some(CheckpointLoopCommand::Resume) => {
                            paused = false;
                        }
                        Some(CheckpointLoopCommand::Stop) | None => {
                            running.store(false, Ordering::SeqCst);
                            break;
                        }
                    }
                }

                // Interval tick
                _ = interval.tick() => {
                    if paused {
                        continue;
                    }

                    // Check if we should checkpoint
                    let should_checkpoint = status.dirty || config.submit_on_empty;

                    if should_checkpoint {
                        // Check if we're in a failure backoff period
                        let in_backoff = status.consecutive_failures > 0 &&
                            status.last_checkpoint.map(|t| t.elapsed() < config.failure_retry_delay).unwrap_or(false);

                        if !in_backoff {
                            self.execute_checkpoint(
                                bucket_id,
                                &config,
                                &mut status,
                                &callback,
                            ).await;
                        }
                    }
                }
            }

            // Check if we should stop due to too many failures
            if status.consecutive_failures >= config.max_consecutive_failures {
                // Pause instead of stopping completely
                paused = true;
            }

            // Check running flag
            if !running.load(Ordering::SeqCst) {
                break;
            }
        }
    }

    /// Execute a single checkpoint submission.
    async fn execute_checkpoint(
        &self,
        bucket_id: BucketId,
        _config: &BatchedCheckpointConfig,
        status: &mut BucketCheckpointStatus,
        callback: &Option<CheckpointCallback>,
    ) {
        let result = self.submit_checkpoint(bucket_id).await;

        // Update status
        status.last_checkpoint = Some(Instant::now());
        status.last_result = Some(result.clone());

        match &result {
            CheckpointResult::Submitted { .. } | CheckpointResult::UpToDate => {
                status.dirty = false;
                status.consecutive_failures = 0;
            }
            CheckpointResult::InsufficientConsensus { .. } => {
                // Keep dirty flag, increment failures
                status.consecutive_failures += 1;
            }
            CheckpointResult::ProvidersUnreachable { .. } => {
                status.consecutive_failures += 1;
            }
            CheckpointResult::NoProviders => {
                status.consecutive_failures += 1;
            }
            CheckpointResult::TransactionFailed { .. }
            | CheckpointResult::MissingConsistencyProof => {
                status.consecutive_failures += 1;
            }
        }

        // Invoke callback if provided
        if let Some(cb) = callback {
            cb(bucket_id, &result);
        }
    }

    // ========================================================================
    // State Persistence (Phase 3+)
    // ========================================================================

    /// Save the current state to a persistence file.
    ///
    /// This saves metrics and provider health history
    /// so they can be restored after a restart.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use storage_client::{CheckpointManager, CheckpointConfig, PersistenceConfig};
    ///
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let manager = CheckpointManager::new("ws://localhost:2222", CheckpointConfig::default()).await?;
    ///
    /// // Save state to file
    /// manager.save_state("/var/lib/storage/checkpoint_state.json").await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn save_state(&self, path: impl Into<std::path::PathBuf>) -> Result<(), ClientError> {
        let persistence = CheckpointPersistence::new(PersistenceConfig::new(path));
        let state = self.export_state().await;
        persistence.save(&state).await
    }

    /// Restore state from a persistence file.
    ///
    /// This restores metrics and provider health history
    /// from a previous session.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use storage_client::{CheckpointManager, CheckpointConfig};
    ///
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let manager = CheckpointManager::new("ws://localhost:2222", CheckpointConfig::default()).await?;
    ///
    /// // Restore state from file
    /// manager.restore_state("/var/lib/storage/checkpoint_state.json").await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn restore_state(
        &self,
        path: impl Into<std::path::PathBuf>,
    ) -> Result<(), ClientError> {
        let persistence = CheckpointPersistence::new(PersistenceConfig::new(path));
        let state = persistence.load().await?;
        self.import_state(&state).await
    }

    /// Export current state as a PersistedCheckpointState.
    ///
    /// Useful for custom persistence implementations or debugging.
    pub async fn export_state(&self) -> PersistedCheckpointState {
        let health_histories = self.health_history.read().await;
        let metrics = self.metrics.read().await;

        StateBuilder::new()
            .with_health_histories(&health_histories)
            .with_metrics(&metrics)
            .build()
    }

    /// Import state from a PersistedCheckpointState.
    ///
    /// Restores health histories and metrics from a persisted state.
    pub async fn import_state(&self, state: &PersistedCheckpointState) -> Result<(), ClientError> {
        // Restore health histories
        {
            let mut health_histories = self.health_history.write().await;
            for persisted in state.health_histories.values() {
                let history = persisted.to_health_history()?;
                health_histories.insert(history.account_id.clone(), history);
            }
        }

        // Restore metrics
        {
            let mut metrics = self.metrics.write().await;
            *metrics = state.metrics.to_checkpoint_metrics();
        }

        tracing::info!(
            "Restored checkpoint state: {} health histories, {} total attempts",
            state.health_histories.len(),
            state.metrics.total_attempts
        );

        Ok(())
    }

    /// Get a copy of all provider health histories.
    ///
    /// Useful for monitoring and diagnostics.
    pub async fn get_health_histories(&self) -> HashMap<AccountId32, ProviderHealthHistory> {
        self.health_history.read().await.clone()
    }

    /// Get health history for a specific provider.
    pub async fn get_provider_health(
        &self,
        provider: &AccountId32,
    ) -> Option<ProviderHealthHistory> {
        self.health_history.read().await.get(provider).cloned()
    }
}

// ============================================================================
// Convenience Functions
// ============================================================================

/// Quick helper to submit a checkpoint for a bucket.
///
/// Creates a temporary CheckpointManager and submits the checkpoint.
pub async fn submit_checkpoint_simple(
    chain_endpoint: &str,
    bucket_id: BucketId,
    provider_endpoints: Vec<String>,
    signer: crate::Signer,
) -> CheckpointResult {
    let manager = match CheckpointManager::new(chain_endpoint, CheckpointConfig::default()).await {
        Ok(m) => m,
        Err(e) => {
            return CheckpointResult::TransactionFailed {
                error: e.to_string(),
            }
        }
    };

    let manager = manager
        .with_providers(provider_endpoints)
        .with_signer(signer);

    manager.submit_checkpoint(bucket_id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CommitmentResponse;

    // ========================================================================
    // CheckpointConfig Tests
    // ========================================================================

    #[test]
    fn test_default_config() {
        let config = CheckpointConfig::default();
        assert_eq!(config.provider_timeout, Duration::from_secs(30));
        assert_eq!(config.max_retries, 3);
        assert_eq!(config.consensus_threshold_percent, 51);
        assert_eq!(config.retry_delay, Duration::from_secs(2));
        assert_eq!(config.provider_cache_ttl, Duration::from_secs(300));
    }

    // ========================================================================
    // BatchedCheckpointConfig Tests
    // ========================================================================

    #[test]
    fn test_batched_config_default() {
        let config = BatchedCheckpointConfig::default();
        assert!(!config.submit_on_empty);
        assert_eq!(config.max_consecutive_failures, 5);
        assert_eq!(config.failure_retry_delay, Duration::from_secs(30));

        match config.interval {
            BatchedInterval::Blocks(blocks) => assert_eq!(blocks, 100),
            _ => panic!("Expected Blocks interval"),
        }
    }

    #[test]
    fn test_batched_interval_blocks() {
        let interval = BatchedInterval::Blocks(50);
        match interval {
            BatchedInterval::Blocks(b) => assert_eq!(b, 50),
            _ => panic!("Expected Blocks"),
        }
    }

    #[test]
    fn test_batched_interval_duration() {
        let interval = BatchedInterval::Duration(Duration::from_secs(120));
        match interval {
            BatchedInterval::Duration(d) => assert_eq!(d, Duration::from_secs(120)),
            _ => panic!("Expected Duration"),
        }
    }

    // ========================================================================
    // ProviderHealthHistory Tests
    // ========================================================================

    #[test]
    fn test_health_history_new() {
        let account = AccountId32::new([1u8; 32]);
        let history = ProviderHealthHistory::new(account.clone());

        assert_eq!(history.account_id, account);
        assert_eq!(history.total_requests, 0);
        assert_eq!(history.successful_requests, 0);
        assert_eq!(history.failed_requests, 0);
        assert_eq!(history.avg_response_time_ms, 0);
        assert!(history.recent_statuses.is_empty());
        assert!(history.last_success.is_none());
        assert!(history.last_failure.is_none());
        assert_eq!(history.consecutive_failures, 0);
    }

    #[test]
    fn test_health_history_record_success() {
        let account = AccountId32::new([1u8; 32]);
        let mut history = ProviderHealthHistory::new(account);

        history.record_success(100);
        assert_eq!(history.total_requests, 1);
        assert_eq!(history.successful_requests, 1);
        assert_eq!(history.failed_requests, 0);
        assert_eq!(history.avg_response_time_ms, 100);
        assert_eq!(history.consecutive_failures, 0);
        assert!(history.last_success.is_some());

        history.record_success(200);
        assert_eq!(history.total_requests, 2);
        assert_eq!(history.successful_requests, 2);
        assert_eq!(history.avg_response_time_ms, 150); // (100 + 200) / 2
    }

    #[test]
    fn test_health_history_record_failure() {
        let account = AccountId32::new([1u8; 32]);
        let mut history = ProviderHealthHistory::new(account);

        history.record_failure("Connection refused".to_string());
        assert_eq!(history.total_requests, 1);
        assert_eq!(history.successful_requests, 0);
        assert_eq!(history.failed_requests, 1);
        assert_eq!(history.consecutive_failures, 1);
        assert!(history.last_failure.is_some());

        history.record_failure("Timeout".to_string());
        assert_eq!(history.consecutive_failures, 2);
    }

    #[test]
    fn test_health_history_success_resets_consecutive_failures() {
        let account = AccountId32::new([1u8; 32]);
        let mut history = ProviderHealthHistory::new(account);

        history.record_failure("Error 1".to_string());
        history.record_failure("Error 2".to_string());
        assert_eq!(history.consecutive_failures, 2);

        history.record_success(50);
        assert_eq!(history.consecutive_failures, 0);
    }

    #[test]
    fn test_health_history_success_rate() {
        let account = AccountId32::new([1u8; 32]);
        let mut history = ProviderHealthHistory::new(account);

        // No requests = 100% success rate (optimistic default)
        assert_eq!(history.success_rate(), 1.0);

        // 1 success, 0 failures = 100%
        history.record_success(100);
        assert_eq!(history.success_rate(), 1.0);

        // 1 success, 1 failure = 50%
        history.record_failure("Error".to_string());
        assert_eq!(history.success_rate(), 0.5);

        // 2 successes, 2 failures = 50%
        history.record_success(100);
        history.record_failure("Error".to_string());
        assert_eq!(history.success_rate(), 0.5);

        // 3 successes, 2 failures = 60%
        history.record_success(100);
        assert_eq!(history.success_rate(), 0.6);
    }

    #[test]
    fn test_health_history_is_healthy() {
        let account = AccountId32::new([1u8; 32]);
        let mut history = ProviderHealthHistory::new(account);

        // New provider with no history is considered healthy
        // (success_rate returns 1.0 for 0 requests)
        assert!(history.is_healthy());

        // After some successes, still healthy
        history.record_success(100);
        history.record_success(100);
        history.record_success(100);
        history.record_success(100);
        assert!(history.is_healthy());

        // After 3 consecutive failures, not healthy
        history.record_failure("Error 1".to_string());
        history.record_failure("Error 2".to_string());
        history.record_failure("Error 3".to_string());
        assert!(!history.is_healthy());
    }

    #[test]
    fn test_health_history_current_status() {
        let account = AccountId32::new([1u8; 32]);
        let mut history = ProviderHealthHistory::new(account);

        // Unknown status when no requests
        assert_eq!(history.current_status(), ProviderStatus::Unknown);

        // Healthy after success
        history.record_success(100);
        assert_eq!(history.current_status(), ProviderStatus::Healthy);

        // Degraded after some failures
        history.record_failure("Error".to_string());
        match history.current_status() {
            ProviderStatus::Degraded { .. } => {}
            _ => panic!("Expected Degraded status"),
        }

        // Unreachable after 5 consecutive failures
        for _ in 0..5 {
            history.record_failure("Error".to_string());
        }
        match history.current_status() {
            ProviderStatus::Unreachable { .. } => {}
            _ => panic!("Expected Unreachable status"),
        }
    }

    #[test]
    fn test_health_history_recent_statuses_limit() {
        let account = AccountId32::new([1u8; 32]);
        let mut history = ProviderHealthHistory::new(account);

        // Add 15 entries
        for i in 0..15 {
            if i % 2 == 0 {
                history.record_success(100);
            } else {
                history.record_failure("Error".to_string());
            }
        }

        // Should only keep last 10
        assert_eq!(history.recent_statuses.len(), 10);
    }

    // ========================================================================
    // BucketCheckpointStatus Tests
    // ========================================================================

    #[test]
    fn test_bucket_status_default() {
        let status = BucketCheckpointStatus::default();
        assert!(!status.dirty);
        assert!(status.last_checkpoint.is_none());
        assert!(status.last_result.is_none());
        assert_eq!(status.consecutive_failures, 0);
    }

    // ========================================================================
    // ProviderStatus Tests
    // ========================================================================

    #[test]
    fn test_provider_status_equality() {
        assert_eq!(ProviderStatus::Healthy, ProviderStatus::Healthy);
        assert_eq!(ProviderStatus::Unknown, ProviderStatus::Unknown);

        let degraded1 = ProviderStatus::Degraded {
            last_error: "Error".to_string(),
        };
        let degraded2 = ProviderStatus::Degraded {
            last_error: "Error".to_string(),
        };
        assert_eq!(degraded1, degraded2);
    }

    // ========================================================================
    // CommitmentCollection Tests
    // ========================================================================

    #[test]
    fn test_commitment_collection_clone() {
        let collection = CommitmentCollection {
            bucket_id: 1,
            mmr_root: H256::zero(),
            start_seq: 0,
            leaf_count: 10,
            signatures: vec![],
            agreeing_providers: vec![],
            disagreeing_providers: vec![],
            unreachable_providers: vec![],
            snapshot: None,
            consistency_proof: None,
        };

        let cloned = collection.clone();
        assert_eq!(cloned.bucket_id, 1);
        assert_eq!(cloned.leaf_count, 10);
    }

    fn test_mmr_root() -> H256 {
        H256::from([7u8; 32])
    }

    fn valid_signature() -> sp_runtime::MultiSignature {
        sp_runtime::MultiSignature::Sr25519(sp_core::sr25519::Signature::from([9u8; 64]))
    }

    fn snapshot(start_seq: u64, leaf_count: u64) -> Commitment {
        Commitment {
            mmr_root: H256::from([3u8; 32]),
            start_seq,
            leaf_count,
        }
    }

    fn collection(
        start_seq: u64,
        leaf_count: u64,
        snapshot: Option<Commitment>,
    ) -> CommitmentCollection {
        CommitmentCollection {
            bucket_id: 1,
            mmr_root: test_mmr_root(),
            start_seq,
            leaf_count,
            signatures: vec![],
            agreeing_providers: vec![],
            disagreeing_providers: vec![],
            unreachable_providers: vec![],
            snapshot,
            consistency_proof: None,
        }
    }

    #[test]
    fn advances_snapshot_follows_the_chain_rule() {
        // The chain rejects a checkpoint that does not move the bucket
        // forward (`SnapshotNotForward`); submitting one only pays a fee.
        assert!(collection(5, 10, None).advances_snapshot());
        assert!(collection(5, 11, Some(snapshot(5, 10))).advances_snapshot());
        assert!(collection(8, 7, Some(snapshot(5, 10))).advances_snapshot());
        assert!(!collection(5, 10, Some(snapshot(5, 10))).advances_snapshot());
        assert!(!collection(5, 9, Some(snapshot(5, 10))).advances_snapshot());
        // The snapshot's commitment again changes nothing.
        let same = Commitment {
            mmr_root: test_mmr_root(),
            ..snapshot(5, 10)
        };
        assert!(!collection(5, 10, Some(same)).advances_snapshot());
    }

    /// The response of a provider with the commitment `commitment` and
    /// `proof`.
    fn signed_response(
        commitment: Commitment,
        proof: Option<MmrConsistencyProof>,
    ) -> CheckpointSignatureResponse {
        let base = CommitmentResponse::new(
            1,
            commitment.mmr_root,
            commitment.start_seq,
            commitment.leaf_count,
            valid_signature(),
        );
        CheckpointSignatureResponse {
            bucket_id: base.bucket_id,
            agreement_id: base.agreement_id,
            mmr_root: base.mmr_root,
            start_seq: base.start_seq,
            leaf_count: base.leaf_count,
            provider_signatures: base.provider_signatures,
            consistency_proof: proof,
        }
    }

    #[test]
    fn a_failed_query_is_retried_only_when_its_answer_may_change() {
        use reqwest::StatusCode;
        for status in [
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::REQUEST_TIMEOUT,
            StatusCode::TOO_MANY_REQUESTS,
        ] {
            assert!(CheckpointManager::retryable(status), "{status}");
        }
        for status in [
            StatusCode::BAD_REQUEST,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
        ] {
            assert!(!CheckpointManager::retryable(status), "{status}");
        }
        assert!(CheckpointManager::behind_snapshot(
            &serde_json::json!({ "error": "prev_out_of_range" })
        ));
        assert!(!CheckpointManager::behind_snapshot(
            &serde_json::json!({ "error": "unknown_agreement" })
        ));
        assert!(!CheckpointManager::behind_snapshot(
            &serde_json::Value::Null
        ));
    }

    #[test]
    fn verified_consistency_proof_takes_the_first_proof_that_verifies() {
        let leaves: Vec<storage_primitives::MmrLeaf> = (0..6u64)
            .map(|i| storage_primitives::MmrLeaf {
                leaf_version: storage_primitives::LEAF_VERSION,
                data_root: H256::from_low_u64_be(i + 1),
                data_size: i + 1,
            })
            .collect();
        let commitment_over = |count: usize| Commitment {
            mmr_root: storage_primitives::mmr::root(&leaves[..count]).unwrap(),
            start_seq: 0,
            leaf_count: count as u64,
        };
        let proof = |prev: u64, count: usize| {
            storage_primitives::mmr::consistency_proof(&leaves[..count], prev)
                .unwrap()
                .unwrap()
        };
        let (snapshot, majority) = (commitment_over(3), commitment_over(6));

        // A proof from another snapshot size does not verify; the next does.
        let responses = vec![
            signed_response(majority, None),
            signed_response(majority, Some(proof(2, 6))),
            signed_response(majority, Some(proof(3, 6))),
        ];
        assert_eq!(
            CheckpointManager::verified_consistency_proof(responses, &snapshot, &majority),
            Some(proof(3, 6))
        );

        let unverified = vec![signed_response(majority, Some(proof(2, 6)))];
        assert_eq!(
            CheckpointManager::verified_consistency_proof(unverified, &snapshot, &majority),
            None
        );
        let mut missing = collection(0, 6, Some(snapshot));
        assert!(missing.missing_consistency_proof());
        missing.consistency_proof = Some(proof(3, 6));
        assert!(!missing.missing_consistency_proof());
    }

    #[test]
    fn needs_consistency_proof_only_for_an_append_to_a_snapshot_with_leaves() {
        assert!(collection(5, 11, Some(snapshot(5, 10))).needs_consistency_proof());
        assert!(!collection(0, 11, None).needs_consistency_proof());
        assert!(!collection(5, 11, Some(snapshot(5, 0))).needs_consistency_proof());
        // A deletion and a repeated commitment take no proof.
        assert!(!collection(8, 7, Some(snapshot(5, 10))).needs_consistency_proof());
        assert!(!collection(5, 10, Some(snapshot(5, 10))).needs_consistency_proof());
    }

    #[test]
    fn commitment_within_floor_accepts_matching_response() {
        let account = AccountId32::new([1u8; 32]);
        let response = CommitmentResponse::new(1, test_mmr_root(), 5, 10, valid_signature());

        assert!(
            CheckpointManager::commitment_within_floor(
                1,
                &account,
                &response.commitment(),
                Some(&snapshot(5, 10))
            ),
            "a well-formed response must be accepted"
        );
        assert!(
            CheckpointManager::commitment_within_floor(1, &account, &response.commitment(), None),
            "without a snapshot there is nothing to be behind"
        );
        // The response itself is what consensus carries forward, so pin the
        // fields it is grouped and submitted by.
        assert_eq!(response.mmr_root, H256::from([7u8; 32]));
        assert_eq!((response.start_seq, response.leaf_count), (5, 10));
        assert_eq!(response.provider_signatures[0].signature, valid_signature());
    }

    #[test]
    fn commitment_within_floor_rejects_range_regression() {
        let account = AccountId32::new([1u8; 32]);

        // start_seq unchanged but the range *end* moved backwards (5+9=14 < 5+10=15):
        // data disappeared with no compensating delete. Must be refused.
        let shrunk_end = CommitmentResponse::new(1, test_mmr_root(), 5, 9, valid_signature());
        assert!(
            !CheckpointManager::commitment_within_floor(
                1,
                &account,
                &shrunk_end.commitment(),
                Some(&snapshot(5, 10))
            ),
            "a range end behind the on-chain snapshot must be refused"
        );

        let rewound_start = CommitmentResponse::new(1, test_mmr_root(), 4, 10, valid_signature());
        assert!(!CheckpointManager::commitment_within_floor(
            1,
            &account,
            &rewound_start.commitment(),
            Some(&snapshot(5, 10))
        ));
    }

    #[test]
    fn commitment_within_floor_accepts_legitimate_delete() {
        // Design: "Delete: Increase start_seq (old leaves no longer in range)".
        // A delete moves start_seq forward and leaf_count down by the same
        // amount, so the range end (start_seq + leaf_count) is unchanged.
        // This must NOT be treated as a regression.
        let account = AccountId32::new([1u8; 32]);
        let post_delete = CommitmentResponse::new(1, test_mmr_root(), 8, 7, valid_signature());

        assert!(
            CheckpointManager::commitment_within_floor(
                1,
                &account,
                &post_delete.commitment(),
                Some(&snapshot(5, 10))
            ),
            "a post-delete range with an unchanged end must be accepted"
        );
    }

    #[test]
    fn test_provider_info_clone() {
        let account = AccountId32::new([1u8; 32]);
        let info = ProviderInfo {
            account_id: account.clone(),
            endpoint: "http://localhost:3333".to_string(),
            public_key: vec![1, 2, 3],
            last_seen: None,
            status: ProviderStatus::Healthy,
        };

        let cloned = info.clone();
        assert_eq!(cloned.account_id, account);
        assert_eq!(cloned.endpoint, "http://localhost:3333");
        assert_eq!(cloned.public_key, vec![1, 2, 3]);
    }

    // ========================================================================
    // CheckpointResult Tests
    // ========================================================================

    #[test]
    fn test_checkpoint_result_variants() {
        let submitted = CheckpointResult::Submitted {
            block_hash: H256::zero(),
            signers: vec![],
        };

        let insufficient = CheckpointResult::InsufficientConsensus {
            agreeing: 1,
            required: 2,
            disagreements: vec![],
        };

        let unreachable = CheckpointResult::ProvidersUnreachable { providers: vec![] };

        let no_providers = CheckpointResult::NoProviders;

        let failed = CheckpointResult::TransactionFailed {
            error: "Test error".to_string(),
        };

        // Test that all variants can be cloned
        let _ = submitted.clone();
        let _ = insufficient.clone();
        let _ = unreachable.clone();
        let _ = no_providers.clone();
        let _ = failed.clone();
    }

    // ========================================================================
    // Multiaddr Parsing Tests (via CheckpointManager helper)
    // ========================================================================

    fn parse_ma(s: &str) -> Result<String, ClientError> {
        CheckpointManager::parse_multiaddr_to_http(s.as_bytes())
    }

    #[test]
    fn multiaddr_ip4_is_http() {
        assert_eq!(
            parse_ma("/ip4/127.0.0.1/tcp/3333").unwrap(),
            "http://127.0.0.1:3333"
        );
    }

    #[test]
    fn multiaddr_ip6_host_is_bracketed() {
        assert_eq!(parse_ma("/ip6/::1/tcp/3333").unwrap(), "http://[::1]:3333");
    }

    #[test]
    fn multiaddr_default_http_port_elided() {
        assert_eq!(
            parse_ma("/ip4/127.0.0.1/tcp/80").unwrap(),
            "http://127.0.0.1"
        );
    }

    #[test]
    fn multiaddr_tls_http_is_https_with_default_port_elided() {
        assert_eq!(
            parse_ma("/dns4/host.example.com/tcp/443/tls/http").unwrap(),
            "https://host.example.com"
        );
    }

    #[test]
    fn multiaddr_tls_keeps_non_default_port() {
        assert_eq!(
            parse_ma("/dns4/host.example.com/tcp/8443/tls/http").unwrap(),
            "https://host.example.com:8443"
        );
    }

    #[test]
    fn multiaddr_http_path_is_appended_the_hosted_provider_form() {
        // The exact form the PreviewNet preset / `--public-multiaddr` advertise.
        assert_eq!(
            parse_ma(
                "/dns4/previewnet.substrate.dev/tcp/443/tls/http/http-path/web3-storage-provider"
            )
            .unwrap(),
            "https://previewnet.substrate.dev/web3-storage-provider"
        );
    }

    #[test]
    fn multiaddr_http_path_is_percent_decoded() {
        assert_eq!(
            parse_ma("/dns4/host.example.com/tcp/443/tls/http/http-path/a%2fb%2fc").unwrap(),
            "https://host.example.com/a/b/c"
        );
    }

    #[test]
    fn multiaddr_without_port_is_rejected() {
        assert!(parse_ma("/ip4/127.0.0.1").is_err());
    }

    #[test]
    fn multiaddr_unsupported_protocol_is_rejected() {
        assert!(parse_ma("/unix/var/run/sock/tcp/3333").is_err());
    }

    // ========================================================================
    // Phase 3: Metrics Tests
    // ========================================================================

    #[test]
    fn test_checkpoint_metrics_default() {
        let metrics = CheckpointMetrics::default();
        assert_eq!(metrics.total_attempts, 0);
        assert_eq!(metrics.successful_submissions, 0);
        assert_eq!(metrics.insufficient_consensus_count, 0);
        assert_eq!(metrics.unreachable_failures, 0);
        assert_eq!(metrics.transaction_failures, 0);
        assert_eq!(metrics.success_rate(), 1.0); // No attempts = 100%
    }

    #[test]
    fn test_checkpoint_metrics_record_success() {
        let mut metrics = CheckpointMetrics::default();

        let result = CheckpointResult::Submitted {
            block_hash: H256::zero(),
            signers: vec![AccountId32::new([1u8; 32]), AccountId32::new([2u8; 32])],
        };

        metrics.record_attempt(&result, 100);

        assert_eq!(metrics.total_attempts, 1);
        assert_eq!(metrics.successful_submissions, 1);
        assert_eq!(metrics.providers_responded, 2);
        assert_eq!(metrics.success_rate(), 1.0);
    }

    #[test]
    fn up_to_date_is_neither_a_submission_nor_a_failure() {
        let mut metrics = CheckpointMetrics::default();
        metrics.record_attempt(&CheckpointResult::UpToDate, 10);
        assert_eq!(metrics.total_attempts, 1);
        assert_eq!(metrics.successful_submissions, 0);
        assert_eq!(metrics.transaction_failures, 0);
        assert_eq!(metrics.insufficient_consensus_count, 0);
        assert_eq!(metrics.unreachable_failures, 0);
    }

    #[test]
    fn test_checkpoint_metrics_record_failures() {
        let mut metrics = CheckpointMetrics::default();

        // Record insufficient consensus
        let result1 = CheckpointResult::InsufficientConsensus {
            agreeing: 1,
            required: 2,
            disagreements: vec![],
        };
        metrics.record_attempt(&result1, 50);
        assert_eq!(metrics.insufficient_consensus_count, 1);

        // Record unreachable
        let result2 = CheckpointResult::ProvidersUnreachable {
            providers: vec![AccountId32::new([1u8; 32])],
        };
        metrics.record_attempt(&result2, 30);
        assert_eq!(metrics.unreachable_failures, 1);

        // Record transaction failure
        let result3 = CheckpointResult::TransactionFailed {
            error: "Test".to_string(),
        };
        metrics.record_attempt(&result3, 20);
        assert_eq!(metrics.transaction_failures, 1);

        // Check totals
        assert_eq!(metrics.total_attempts, 3);
        assert_eq!(metrics.successful_submissions, 0);
        assert_eq!(metrics.success_rate(), 0.0);
    }

    // ========================================================================
    // CheckpointMetrics Rolling Average Tests
    // ========================================================================

    #[test]
    fn test_metrics_rolling_average_first_submission() {
        let mut metrics = CheckpointMetrics::default();
        let result = CheckpointResult::Submitted {
            block_hash: H256::zero(),
            signers: vec![AccountId32::new([1u8; 32])],
        };

        metrics.record_attempt(&result, 200);

        assert_eq!(metrics.successful_submissions, 1);
        assert_eq!(metrics.avg_submission_time_ms, 200);
    }

    #[test]
    fn test_metrics_rolling_average_multiple_submissions() {
        let mut metrics = CheckpointMetrics::default();
        let result = CheckpointResult::Submitted {
            block_hash: H256::zero(),
            signers: vec![AccountId32::new([1u8; 32])],
        };

        metrics.record_attempt(&result, 100);
        assert_eq!(metrics.avg_submission_time_ms, 100);

        metrics.record_attempt(&result, 200);
        assert_eq!(metrics.avg_submission_time_ms, 150); // (100 + 200) / 2

        metrics.record_attempt(&result, 300);
        assert_eq!(metrics.avg_submission_time_ms, 200); // (150*2 + 300) / 3 = 200
    }

    #[test]
    fn test_metrics_rolling_average_ignores_failures() {
        let mut metrics = CheckpointMetrics::default();
        let success = CheckpointResult::Submitted {
            block_hash: H256::zero(),
            signers: vec![AccountId32::new([1u8; 32])],
        };
        let failure = CheckpointResult::TransactionFailed {
            error: "timeout".to_string(),
        };

        metrics.record_attempt(&success, 100);
        assert_eq!(metrics.avg_submission_time_ms, 100);

        // Failure should not change the submission time average
        metrics.record_attempt(&failure, 5000);
        assert_eq!(metrics.avg_submission_time_ms, 100);

        metrics.record_attempt(&success, 200);
        assert_eq!(metrics.avg_submission_time_ms, 150);
    }
}
