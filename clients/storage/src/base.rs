// SPDX-License-Identifier: Apache-2.0

//! Base client infrastructure for connecting to the storage system.
//!
//! Provides common functionality shared across all client types:
//! - Substrate connection management
//! - HTTP client for provider nodes
//! - Error handling
//! - Utility functions

use crate::substrate::SubstrateClient;
use reqwest::Client as HttpClient;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use storage_primitives::BucketId;
use thiserror::Error;

/// Client errors.
#[derive(Error, Debug)]
pub enum ClientError {
    /// The HTTP request did not complete: no connection, a TLS failure, or
    /// a response body that could not be read.
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),

    /// The provider answered `request` with a non-success HTTP status, for
    /// example 403 when the signer lacks the bucket role the route needs, or
    /// 404 when the provider has no such node or bucket.
    #[error("{request} failed: HTTP {status}")]
    HttpStatus {
        /// Method and route, e.g. `PUT /node`.
        request: &'static str,
        /// HTTP status code.
        status: u16,
    },

    /// A request or response body could not be encoded or decoded.
    #[error("Serialization error: {0}")]
    Serialization(String),

    /// Data from a provider does not match its hash or Merkle proof, or a
    /// `/read` response is incomplete or inconsistent.
    #[error("Data verification failed")]
    VerificationFailed,

    /// A provider did not answer within the timeout.
    #[error("Provider unavailable: {0}")]
    ProviderUnavailable(String),

    /// A chain RPC call, storage read or transaction failed.
    #[error("Chain error: {0}")]
    Chain(String),

    /// The provider node answered `/negotiate` with a non-success status.
    /// `code` and `details` come from the node's JSON error body, and are
    /// `None` when the body is not one.
    #[error(
        "Provider rejected /negotiate with status {status}: {}",
        negotiate_reason(code, details)
    )]
    NegotiateRejected {
        status: u16,
        code: Option<String>,
        details: Option<serde_json::Value>,
    },

    /// A setting the call needs is missing or invalid, for example no
    /// signer.
    #[error("Configuration error: {0}")]
    Config(String),

    /// Reading or writing the local checkpoint state file failed.
    #[error("Storage error: {0}")]
    Storage(String),

    /// Encrypting or decrypting failed: the wrong key, tampered or
    /// truncated data, or an unknown encryption format version.
    #[error("Encryption error: {0}")]
    Encryption(String),
}

fn negotiate_reason(code: &Option<String>, details: &Option<serde_json::Value>) -> String {
    match (code, details) {
        (Some(code), Some(details)) => format!("{code} {details}"),
        (Some(code), None) => code.clone(),
        _ => "no error code".to_string(),
    }
}

/// Configuration for connecting to the storage system.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// WebSocket URL for the substrate node (e.g., "ws://localhost:2222")
    pub chain_ws_url: String,
    /// Provider node URLs. Writes use the first one. Reads query them in
    /// order until one serves the data. When empty, reads take the bucket's
    /// providers from chain, which needs a chain connection.
    pub provider_urls: Vec<String>,
    /// Request timeout in seconds
    pub timeout_secs: u64,
    /// Enable automatic retries
    // TODO: never read. Implement retries or remove the field.
    pub enable_retries: bool,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            chain_ws_url: "ws://localhost:2222".to_string(),
            provider_urls: vec!["http://localhost:3333".to_string()],
            timeout_secs: 30,
            enable_retries: true,
        }
    }
}

/// Base client for interacting with the storage system.
///
/// This provides common functionality for all specialized clients.
pub struct BaseClient {
    /// HTTP client for provider nodes
    pub(crate) http: HttpClient,
    /// Configuration
    pub(crate) config: ClientConfig,
    /// Substrate API client for on-chain operations
    pub(crate) chain_client: Option<Arc<SubstrateClient>>,
    /// Per bucket, the provider URLs a read queries, in order.
    read_providers: Mutex<HashMap<BucketId, Vec<String>>>,
}

impl BaseClient {
    /// Create a new base client.
    ///
    /// Note: This does not connect to the chain. Use `connect_chain()` to establish
    /// a connection for on-chain operations.
    pub fn new(config: ClientConfig) -> Result<Self, ClientError> {
        let http = HttpClient::builder()
            .timeout(std::time::Duration::from_secs(config.timeout_secs))
            .build()
            .map_err(|e| ClientError::Config(e.to_string()))?;

        Ok(Self {
            http,
            config,
            chain_client: None,
            read_providers: Mutex::new(HashMap::new()),
        })
    }

    /// Connect to the substrate chain.
    ///
    /// This must be called before any on-chain operations can be performed.
    pub async fn connect_chain(&mut self) -> Result<(), ClientError> {
        let client = SubstrateClient::connect(&self.config.chain_ws_url).await?;
        self.chain_client = Some(Arc::new(client));
        Ok(())
    }

    /// Get the chain client, returning an error if not connected.
    pub(crate) fn chain(&self) -> Result<&SubstrateClient, ClientError> {
        self.chain_client
            .as_ref()
            .map(|c| c.as_ref())
            .ok_or_else(|| {
                ClientError::Config(
                    "Not connected to chain. Call connect_chain() first.".to_string(),
                )
            })
    }

    /// Set the signer for submitting extrinsics.
    ///
    /// Must be called after `connect_chain()`.
    pub fn set_signer(&mut self, signer: crate::Signer) -> Result<(), ClientError> {
        if let Some(client) = self.chain_client.as_mut() {
            let client = Arc::make_mut(client);
            *client = client.clone().with_signer(signer);
            Ok(())
        } else {
            Err(ClientError::Config(
                "Must connect to chain before setting signer".to_string(),
            ))
        }
    }

    /// The provider URLs a read of `bucket_id` queries, in order: the
    /// configured `provider_urls`, or, when there are none, the bucket's
    /// providers on chain, those that acknowledged the current snapshot first
    /// (see [`crate::read_providers`]). The client keeps the list per bucket
    /// until [`Self::clear_read_providers`], so its order does not follow
    /// later checkpoints. The flag is `true` when the list comes from an
    /// earlier call.
    pub(crate) async fn read_provider_urls(
        &self,
        bucket_id: BucketId,
    ) -> Result<(Vec<String>, bool), ClientError> {
        if let Some(urls) = self.read_providers_lock().get(&bucket_id) {
            return Ok((urls.clone(), true));
        }
        let urls = if !self.config.provider_urls.is_empty() {
            self.config.provider_urls.clone()
        } else {
            let chain = self.chain_client.as_deref().ok_or_else(|| {
                ClientError::Config(
                    "No provider URLs configured and not connected to chain".to_string(),
                )
            })?;
            crate::read_providers::resolve_read_providers(chain, bucket_id).await?
        };
        if urls.is_empty() {
            return Err(ClientError::Chain(format!(
                "Bucket {bucket_id} has no provider with an HTTP endpoint"
            )));
        }
        self.read_providers_lock().insert(bucket_id, urls.clone());
        Ok((urls, false))
    }

    /// Move `url` to the front of the bucket's read providers, so that the
    /// next read queries it first.
    pub(crate) fn move_read_provider_to_front(&self, bucket_id: BucketId, url: &str) {
        if let Some(urls) = self.read_providers_lock().get_mut(&bucket_id) {
            if let Some(index) = urls.iter().position(|u| u == url) {
                urls[..=index].rotate_right(1);
            }
        }
    }

    /// Remove the bucket's read providers, so that the next read takes them
    /// from the configuration or the chain again.
    pub(crate) fn clear_read_providers(&self, bucket_id: BucketId) {
        self.read_providers_lock().remove(&bucket_id);
    }

    fn read_providers_lock(&self) -> MutexGuard<'_, HashMap<BucketId, Vec<String>>> {
        // The map stays consistent if a thread panics while it has the lock.
        self.read_providers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The provider URL writes and per-provider requests use: the first
    /// configured URL.
    ///
    /// TODO: with no configured URL, take the bucket's primaries from chain,
    /// and write to each of them (step 1 of the flow under Multi-Provider
    /// Coordination in `docs/design/scalable-web3-storage-implementation.md`).
    pub(crate) fn get_provider_url(&self) -> Result<&str, ClientError> {
        self.config
            .provider_urls
            .first()
            .map(|s| s.as_str())
            .ok_or_else(|| ClientError::Config("No provider URLs configured".to_string()))
    }
}

/// Chunking strategy for data upload.
#[derive(Debug, Clone, Copy)]
pub enum ChunkingStrategy {
    /// Fixed-size chunks (default: `DEFAULT_CHUNK_SIZE`). The provider commits
    /// only chunks of `DEFAULT_CHUNK_SIZE` bytes, except a last chunk of 1 to
    /// `DEFAULT_CHUNK_SIZE` bytes. Use `DEFAULT_CHUNK_SIZE`.
    Fixed(usize),
    /// TODO: Content-defined chunking (not yet implemented)
    ///
    /// ContentDefined {
    ///     min_size: usize,
    ///     target_size: usize,
    ///     max_size: usize,
    /// },
    ContentDefined,
}

impl Default for ChunkingStrategy {
    fn default() -> Self {
        Self::Fixed(storage_primitives::DEFAULT_CHUNK_SIZE as usize)
    }
}

/// Result type for client operations.
pub type ClientResult<T> = Result<T, ClientError>;
