// SPDX-License-Identifier: Apache-2.0

//! Challenge Responder - Automated response to on-chain challenges.
//!
//! This crate provides a background service that reacts to
//! `ChallengeCreated` events (fanned out by the chain-state coordinator)
//! against this provider and automatically responds with the required proof
//! data. A full `Challenges` scan runs at startup and on every stream
//! (re)subscription to catch challenges raised while the node was down. A
//! periodic scan also runs every `poll_interval`: a missed `ChallengeCreated`
//! event means an unanswered challenge, and the provider is slashed for it.

use provider_events::{BlockEvent, BlockEventRx};
use sp_core::H256;
use sp_runtime::AccountId32;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use storage_primitives::{BucketId, ChunkLocation, Commitment, MmrProof};
use tokio::sync::{broadcast, oneshot};
use tokio::time::Instant;

/// What proof data a failure was about.
///
/// `get_mmr_proof` and `get_chunk_at_index` identify what they're looking
/// for differently (a bucket and leaf index vs. a data root and chunk
/// index), so a single error payload can't share fields across both without
/// fields that don't apply to one side or the other.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ProofTarget {
    /// A leaf of a bucket's MMR commitment.
    MmrLeaf {
        bucket_id: BucketId,
        leaf_index: u64,
    },
    /// A chunk under a data root.
    Chunk { data_root: H256, chunk_index: u64 },
}

/// Errors surfaced by the challenge responder.
///
/// Each variant names one condition and implies one response to it, rather
/// than only naming which layer the failure came from.
/// [`ChallengeError::risks_slashing`] lets a caller act on that meaning
/// without matching every variant.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ChallengeError {
    /// The requested proof data is absent from local storage, or does not
    /// match the challenged commitment. Unless the data is restored before
    /// the deadline, or the challenge is not a replica challenge and the leaf
    /// is below the bucket snapshot's `start_seq` (answered with `Deleted`),
    /// the provider's entire stake is slashed.
    /// Retrying will not help.
    #[error("proof data is missing: {target:?}")]
    ProofDataMissing {
        /// What could not be found.
        target: ProofTarget,
    },
    /// The storage backend itself failed - a database read errored, or a
    /// stored record could not be decoded. The proof data may still be
    /// present. Operator action: inspect, restart, or restore the backend,
    /// then retry.
    #[error("storage backend unavailable: {reason}")]
    Storage {
        /// The backend's own error, as text.
        reason: String,
    },
    /// A chain call failed: the chain was unreachable, rejected the call, or
    /// returned a value that could not be decoded.
    #[error("chain call failed: {reason}")]
    Chain {
        /// What went wrong.
        reason: String,
    },
    /// The chain included the response, but its dispatch failed (for
    /// example, the proof did not verify). Resubmitting the same response
    /// fails the same way and pays the fee again.
    #[error("response rejected by the chain: {reason}")]
    Rejected {
        /// What went wrong.
        reason: String,
    },
}

impl ChallengeError {
    /// Whether this failure, left unresolved, leads to the provider's stake
    /// being slashed at the challenge deadline.
    pub fn risks_slashing(&self) -> bool {
        matches!(self, Self::ProofDataMissing { .. })
    }
}

/// Local proof data the responder needs to answer a challenge.
///
/// Backed by the provider node's storage backend; kept narrow so this crate
/// stays decoupled from the full storage engine.
pub trait ChallengeProofSource: Send + Sync {
    /// Generate an MMR proof for `leaf_index` against the exact cited
    /// commitment state (which later commits or prunes may have moved past).
    fn get_mmr_proof_for_commitment(
        &self,
        bucket_id: BucketId,
        commitment: &Commitment,
        leaf_index: u64,
    ) -> Result<MmrProof, ChallengeError>;

    /// Fetch a chunk and its Merkle proof (sibling hashes up to the data root)
    /// under the given data root.
    fn get_chunk_at_index(
        &self,
        data_root: H256,
        chunk_index: u64,
    ) -> Result<(Vec<u8>, Vec<H256>), ChallengeError>;
}

/// Default [`ChallengeResponderConfig::read_timeout`].
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Default [`ChallengeResponderConfig::scan_timeout`].
pub const DEFAULT_SCAN_TIMEOUT: Duration = Duration::from_secs(300);
/// Default [`ChallengeResponderConfig::proof_timeout`].
pub const DEFAULT_PROOF_TIMEOUT: Duration = Duration::from_secs(30);
/// Default [`ChallengeResponderConfig::retry_interval`].
pub const DEFAULT_RETRY_INTERVAL: Duration = Duration::from_secs(60);

/// Configuration for the challenge responder.
#[derive(Clone, Debug)]
pub struct ChallengeResponderConfig {
    /// Account this responder acts for; used to filter `ChallengeCreated`
    /// events down to our own challenges. Validated by the caller before the
    /// responder starts.
    pub provider_account: AccountId32,
    /// Interval between periodic full `Challenges` reconciliation scans.
    /// Challenges are normally handled event-driven; zero disables the scan.
    pub poll_interval: Duration,
    /// Maximum time for one challenge read from the chain.
    pub read_timeout: Duration,
    /// Maximum time for a full `Challenges` scan. A scan over the light
    /// client takes longer than a single read.
    pub scan_timeout: Duration,
    /// Maximum time one attempt waits for a proof from local storage. The
    /// proof task continues after that, and a later attempt uses its result.
    pub proof_timeout: Duration,
    /// Delay before a scan that retries a failed or timed-out challenge read,
    /// proof or submission. Applies even when `poll_interval` is zero.
    pub retry_interval: Duration,
}

impl ChallengeResponderConfig {
    /// Config for `provider_account` with the default intervals and timeouts.
    pub fn new(provider_account: AccountId32) -> Self {
        Self {
            provider_account,
            poll_interval: Duration::from_secs(300),
            read_timeout: DEFAULT_READ_TIMEOUT,
            scan_timeout: DEFAULT_SCAN_TIMEOUT,
            proof_timeout: DEFAULT_PROOF_TIMEOUT,
            retry_interval: DEFAULT_RETRY_INTERVAL,
        }
    }
}

/// Information about a detected challenge.
#[derive(Clone, Debug)]
pub struct DetectedChallenge {
    /// Bucket being challenged.
    pub bucket_id: BucketId,
    /// Challenge deadline (block number).
    pub deadline: u32,
    /// Challenge index within the deadline.
    pub index: u16,
    /// The commitment being challenged; on-chain proof verification is bound
    /// to the exact `(target.leaf_index, commitment.leaf_count)` position.
    pub commitment: Commitment,
    /// Leaf + chunk to prove.
    pub target: ChunkLocation,
}

/// Result of responding to a challenge.
#[derive(Clone, Debug)]
pub enum ChallengeResponseResult {
    /// Successfully submitted response.
    Success {
        challenge_id: (u32, u16),
        block_hash: H256,
    },
    /// Gathering proof data failed or timed out for a reason other than the
    /// data being missing (e.g. the storage backend itself errored), or the
    /// data is missing and the chain reads that decide whether it was deleted
    /// failed. Retryable: the responder scans again after `retry_interval`.
    ProofGenerationFailed {
        challenge_id: (u32, u16),
        error: String,
    },
    /// Submitting the response failed before the chain could judge it (the
    /// connection or the transaction watch failed). Retryable: the responder
    /// scans again after `retry_interval`.
    SubmissionFailed {
        challenge_id: (u32, u16),
        error: String,
    },
    /// The chain included the response, but its dispatch failed. The
    /// responder submits a response to this challenge again only when it
    /// differs from the one the chain rejected, for example after the proof
    /// data was restored. Unless a response is accepted by the deadline, the
    /// provider's stake is slashed.
    ResponseRejected {
        challenge_id: (u32, u16),
        error: String,
    },
    /// The challenge no longer exists on chain: it was answered (possibly by
    /// an earlier attempt of this responder), cancelled by the challenger or
    /// resolved after its deadline. Nothing is left to submit.
    ChallengeClosed { challenge_id: (u32, u16) },
    /// The proof data is absent from local storage, or does not match the
    /// challenged commitment. Unless it is restored before the deadline, the
    /// provider's stake is slashed. After a restore, the next scan answers
    /// the challenge; with `poll_interval` zero, no scan runs on a timer.
    DataNotFound {
        challenge_id: (u32, u16),
        bucket_id: BucketId,
        leaf_index: u64,
    },
}

impl ChallengeResponseResult {
    /// Whether another attempt can succeed: proof gathering or the
    /// submission transport failed.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::ProofGenerationFailed { .. } | Self::SubmissionFailed { .. }
        )
    }
}

/// The call that created a challenge. It decides which responses are valid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChallengeKind {
    /// `challenge_checkpoint`: the bucket's snapshot at creation.
    Checkpoint,
    /// `challenge_offchain`: a commitment that the provider signed off chain.
    Offchain,
    /// `challenge_replica`: the replica's last confirmed sync. The chain
    /// rejects the `Deleted` response for it.
    Replica,
}

/// Trait abstracting chain interactions for the challenge responder.
#[async_trait::async_trait]
pub trait ChallengeChainClient: Send + Sync {
    /// Poll the chain for active challenges targeting this provider.
    async fn poll_challenges(&self) -> Result<Vec<DetectedChallenge>, ChallengeError>;

    /// Point-read a single challenge by id, `None` if it is gone (already
    /// responded / resolved) or targets another provider. Backs the
    /// event-driven path, where `ChallengeCreated` carries the id but not
    /// the proof parameters.
    async fn fetch_challenge(
        &self,
        deadline: u32,
        index: u16,
    ) -> Result<Option<DetectedChallenge>, ChallengeError>;

    /// The kind of the challenge at `(deadline, index)`, `None` if it is gone.
    async fn fetch_challenge_kind(
        &self,
        deadline: u32,
        index: u16,
    ) -> Result<Option<ChallengeKind>, ChallengeError>;

    /// `start_seq` of the bucket's current snapshot; `None` if the bucket has
    /// no snapshot.
    async fn fetch_snapshot_start_seq(
        &self,
        bucket_id: BucketId,
    ) -> Result<Option<u64>, ChallengeError>;

    /// Submit a challenge response transaction.
    async fn submit_response(
        &self,
        challenge_id: (u32, u16),
        response: ChallengeResponse,
    ) -> Result<H256, ChallengeError>;
}

/// A response the responder submits for a challenge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChallengeResponse {
    /// The challenged chunk, the leaf's MMR proof and the chunk's Merkle proof
    /// under the leaf's `data_root`.
    Proof {
        chunk_data: Vec<u8>,
        mmr_proof: MmrProof,
        chunk_proof: Vec<H256>,
    },
    /// The challenged `chunk_index` is at or beyond the leaf's chunk count, so
    /// only the leaf's MMR proof goes on chain.
    ChunkOutOfRange { mmr_proof: MmrProof },
    /// The bucket's snapshot starts past the challenged leaf, so a deletion
    /// removed it. The chain checks the snapshot itself; the response has no
    /// payload.
    Deleted,
}

#[async_trait::async_trait]
impl<T: ChallengeChainClient> ChallengeChainClient for Arc<T> {
    async fn poll_challenges(&self) -> Result<Vec<DetectedChallenge>, ChallengeError> {
        self.as_ref().poll_challenges().await
    }

    async fn fetch_challenge(
        &self,
        deadline: u32,
        index: u16,
    ) -> Result<Option<DetectedChallenge>, ChallengeError> {
        self.as_ref().fetch_challenge(deadline, index).await
    }

    async fn fetch_challenge_kind(
        &self,
        deadline: u32,
        index: u16,
    ) -> Result<Option<ChallengeKind>, ChallengeError> {
        self.as_ref().fetch_challenge_kind(deadline, index).await
    }

    async fn fetch_snapshot_start_seq(
        &self,
        bucket_id: BucketId,
    ) -> Result<Option<u64>, ChallengeError> {
        self.as_ref().fetch_snapshot_start_seq(bucket_id).await
    }

    async fn submit_response(
        &self,
        challenge_id: (u32, u16),
        response: ChallengeResponse,
    ) -> Result<H256, ChallengeError> {
        self.as_ref().submit_response(challenge_id, response).await
    }
}

/// Handle to a running challenge responder. Dropping it stops the responder.
pub struct ChallengeResponderHandle {
    stop_tx: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<()>,
}

impl ChallengeResponderHandle {
    /// Resolves when the responder task ends. This future keeps the stop
    /// handle alive, so the task ends only on a panic.
    pub async fn finished(self) -> Result<(), tokio::task::JoinError> {
        let _stop_tx = self.stop_tx;
        self.task.await
    }

    /// Stop the responder and wait for its task to end.
    pub async fn stop(self) -> Result<(), tokio::task::JoinError> {
        // A send error means the task has already ended.
        let _ = self.stop_tx.send(());
        self.task.await
    }
}

/// Why gathering a proof failed.
enum ProofFailure {
    /// A storage read failed: `what` names the step. The leaf may have been
    /// deleted, which the responder checks against the bucket's snapshot.
    Unprovable {
        what: &'static str,
        error: ChallengeError,
    },
    /// A failure that has no deletion explanation, already mapped to the
    /// result to report.
    Other(ChallengeResponseResult),
}

/// A proof-gathering task on the blocking pool.
type ProofTask = tokio::task::JoinHandle<Result<ChallengeResponse, ProofFailure>>;

/// Challenge responder service.
pub struct ChallengeResponder {
    config: ChallengeResponderConfig,
    proof_source: Arc<dyn ChallengeProofSource>,
    chain_client: Box<dyn ChallengeChainClient>,
    /// Proof tasks that did not finish within `proof_timeout`, by challenge.
    /// A timeout does not stop the task, so the next attempt waits for the
    /// same task and uses its result.
    proof_tasks: HashMap<(u32, u16), ProofTask>,
    /// The response the chain rejected at dispatch, by challenge. The same
    /// response fails the same way and pays the fee again.
    rejections: HashMap<(u32, u16), ChallengeResponse>,
}

impl ChallengeResponder {
    /// Create a new challenge responder.
    pub fn new(
        config: ChallengeResponderConfig,
        proof_source: Arc<dyn ChallengeProofSource>,
        chain_client: Box<dyn ChallengeChainClient>,
    ) -> Self {
        Self {
            config,
            proof_source,
            chain_client,
            proof_tasks: HashMap::new(),
            rejections: HashMap::new(),
        }
    }

    /// Start the challenge responder background service.
    ///
    /// `events_rx` is a subscription to the chain-state coordinator's block
    /// event fan-out; the responder reacts to `ChallengeCreated` events and
    /// reconciles with a full scan on `Resubscribed`, on lag, and every
    /// `poll_interval`.
    pub fn start(
        self,
        events_rx: BlockEventRx,
        callback: Option<Arc<dyn Fn(ChallengeResponseResult) + Send + Sync>>,
    ) -> ChallengeResponderHandle {
        let (stop_tx, stop_rx) = oneshot::channel();
        let task = tokio::spawn(self.run_loop(stop_rx, events_rx, callback));
        ChallengeResponderHandle { stop_tx, task }
    }

    /// Main responder loop.
    async fn run_loop(
        mut self,
        mut stop_rx: oneshot::Receiver<()>,
        mut events_rx: BlockEventRx,
        callback: Option<Arc<dyn Fn(ChallengeResponseResult) + Send + Sync>>,
    ) {
        // A closed broadcast channel (follower gone) yields `Closed` on every
        // poll; disarm the events select arm then, or the loop busy-spins.
        let mut events_open = true;
        // Time of the next timed scan: the periodic scan that runs every
        // `poll_interval`, or an earlier scan that retries a failed read,
        // proof or submission. With a non-zero `poll_interval`, the first
        // scan runs at startup, for challenges raised while the node was
        // down. With zero, that scan comes from the follower's
        // `Resubscribed` event on its first connect.
        let mut next_scan = (!self.config.poll_interval.is_zero()).then(Instant::now);

        loop {
            tokio::select! {
                // Check the stop signal (or a dropped handle) first.
                biased;

                _ = &mut stop_rx => {
                    tracing::info!("Challenge responder stopping");
                    break;
                }
                event = events_rx.recv(), if events_open => {
                    if matches!(event, Err(broadcast::error::RecvError::Closed)) {
                        events_open = false;
                        continue;
                    }
                    match event {
                        Ok(BlockEvent::ChallengeCreated { deadline, index, provider, .. }) => {
                            // Only challenges against our own account are actionable.
                            if self.config.provider_account != provider {
                                continue;
                            }
                            if !self.respond_to_event(deadline, index, &callback).await {
                                let retry = Instant::now() + self.config.retry_interval;
                                next_scan = Some(next_scan.map_or(retry, |scan| scan.min(retry)));
                            }
                        }
                        Ok(BlockEvent::Resubscribed { .. }) | Err(broadcast::error::RecvError::Lagged(_)) => {
                            // Events may have been missed: reconcile with a scan.
                            next_scan = self.scan_and_respond(&callback).await;
                        }
                        Ok(_) | Err(broadcast::error::RecvError::Closed) => {}
                    }
                }
                _ = wait_until(next_scan) => {
                    next_scan = self.scan_and_respond(&callback).await;
                }
            }
        }
    }

    /// Respond to the challenge a `ChallengeCreated` event announced. Returns
    /// `false` when the read or the response failed in a way a retry can fix.
    async fn respond_to_event(
        &mut self,
        deadline: u32,
        index: u16,
        callback: &Option<Arc<dyn Fn(ChallengeResponseResult) + Send + Sync>>,
    ) -> bool {
        match with_timeout(
            "fetch_challenge",
            self.config.read_timeout,
            self.chain_client.fetch_challenge(deadline, index),
        )
        .await
        {
            Ok(Some(challenge)) => {
                tracing::info!(
                    "Challenge event for bucket {} (deadline: {}, index: {})",
                    challenge.bucket_id,
                    deadline,
                    index
                );
                let result = self.respond_to_challenge(&challenge).await;
                let complete = !result.is_retryable();
                if let Some(ref cb) = callback {
                    cb(result);
                }
                complete
            }
            Ok(None) => true,
            Err(e) => {
                tracing::warn!("Failed to fetch challenge {deadline}/{index} after event: {e}");
                false
            }
        }
    }

    /// Full `Challenges` scan; respond to everything targeting this provider.
    /// Returns the time of the next timed scan: after `retry_interval` when
    /// the scan or a response failed in a way a retry can fix, otherwise
    /// after `poll_interval`, or `None` when `poll_interval` is zero.
    async fn scan_and_respond(
        &mut self,
        callback: &Option<Arc<dyn Fn(ChallengeResponseResult) + Send + Sync>>,
    ) -> Option<Instant> {
        let complete = match with_timeout(
            "poll_challenges",
            self.config.scan_timeout,
            self.chain_client.poll_challenges(),
        )
        .await
        {
            Ok(challenges) => {
                let open: HashSet<(u32, u16)> = challenges
                    .iter()
                    .map(|challenge| (challenge.deadline, challenge.index))
                    .collect();
                self.proof_tasks
                    .retain(|challenge_id, _| open.contains(challenge_id));
                self.rejections
                    .retain(|challenge_id, _| open.contains(challenge_id));

                let mut complete = true;
                for challenge in challenges {
                    tracing::info!(
                        "Detected challenge for bucket {} (deadline: {}, index: {})",
                        challenge.bucket_id,
                        challenge.deadline,
                        challenge.index
                    );

                    let result = self.respond_to_challenge(&challenge).await;
                    complete &= !result.is_retryable();
                    if let Some(ref cb) = callback {
                        cb(result);
                    }
                }
                complete
            }
            Err(e) => {
                tracing::warn!("Failed to poll for challenges: {}", e);
                false
            }
        };
        if !complete {
            Some(Instant::now() + self.config.retry_interval)
        } else if self.config.poll_interval.is_zero() {
            None
        } else {
            Some(Instant::now() + self.config.poll_interval)
        }
    }

    /// The response for a challenge whose proof could not be gathered: `Deleted`
    /// when the challenge is not a replica challenge and the bucket's snapshot
    /// starts past the challenged leaf, the same check the chain makes.
    /// Otherwise the result that reports the proof failure.
    async fn deleted_response(
        &self,
        challenge: &DetectedChallenge,
        what: &str,
        proof_error: &ChallengeError,
    ) -> Result<ChallengeResponse, ChallengeResponseResult> {
        let challenge_id = (challenge.deadline, challenge.index);
        let read_failed = |read: &str, error: ChallengeError| {
            generation_failed(
                challenge_id,
                format!("{what}: {proof_error}; and {read} failed: {error}"),
            )
        };

        // The two reads can land on different blocks. The chain decides on
        // submission, so a stale answer only changes what a retry does.
        let kind = with_timeout(
            "fetch_challenge_kind",
            self.config.read_timeout,
            self.chain_client
                .fetch_challenge_kind(challenge.deadline, challenge.index),
        )
        .await
        .map_err(|error| read_failed("reading the challenge kind", error))?;
        // A replica is liable for its last sync, deleted or not. A challenge
        // that is gone needs no response.
        if kind.is_none_or(|kind| kind == ChallengeKind::Replica) {
            return Err(proof_failure(challenge, what, proof_error));
        }

        let snapshot_start_seq = with_timeout(
            "fetch_snapshot_start_seq",
            self.config.read_timeout,
            self.chain_client
                .fetch_snapshot_start_seq(challenge.bucket_id),
        )
        .await
        .map_err(|error| read_failed("reading the bucket snapshot", error))?;
        let challenged_seq = challenge
            .commitment
            .start_seq
            .saturating_add(challenge.target.leaf_index);
        if snapshot_start_seq.is_some_and(|start_seq| challenged_seq < start_seq) {
            tracing::info!(
                "Challenge {challenge_id:?} targets leaf {challenged_seq}, which the bucket's snapshot (start_seq {snapshot_start_seq:?}) deleted; responding with Deleted"
            );
            return Ok(ChallengeResponse::Deleted);
        }
        Err(proof_failure(challenge, what, proof_error))
    }

    /// Respond to a specific challenge.
    async fn respond_to_challenge(
        &mut self,
        challenge: &DetectedChallenge,
    ) -> ChallengeResponseResult {
        let challenge_id = (challenge.deadline, challenge.index);

        tracing::info!(
            "Responding to challenge {:?} for bucket {}",
            challenge_id,
            challenge.bucket_id
        );

        let unfinished = self.proof_tasks.remove(&challenge_id);
        let mut task = unfinished.unwrap_or_else(|| {
            // Storage reads block, so they run on the blocking pool.
            let proof_source = Arc::clone(&self.proof_source);
            let detected = challenge.clone();
            tokio::task::spawn_blocking(move || build_response(&*proof_source, &detected))
        });
        let response = match tokio::time::timeout(self.config.proof_timeout, &mut task).await {
            Ok(Ok(Ok(response))) => response,
            Ok(Ok(Err(ProofFailure::Other(result)))) => return result,
            Ok(Ok(Err(ProofFailure::Unprovable { what, error }))) => {
                match self.deleted_response(challenge, what, &error).await {
                    Ok(response) => response,
                    Err(result) => return result,
                }
            }
            Ok(Err(join_error)) => return generation_failed(challenge_id, join_error.to_string()),
            Err(_) => {
                self.proof_tasks.insert(challenge_id, task);
                return generation_failed(
                    challenge_id,
                    format!(
                        "gathering the proof has taken longer than {:?}; the next attempt waits \
                         for the same proof; the stake is slashed unless a response is included \
                         by anchor block {}",
                        self.config.proof_timeout, challenge.deadline
                    ),
                );
            }
        };

        if self.rejections.get(&challenge_id) == Some(&response) {
            let error = "the chain rejected this response before and the proof data has not \
                         changed; not submitting it again"
                .to_string();
            tracing::error!("Challenge {challenge_id:?}: {error}");
            return ChallengeResponseResult::ResponseRejected {
                challenge_id,
                error,
            };
        }

        // Step 3: submit and report the outcome
        match self
            .chain_client
            .submit_response(challenge_id, response.clone())
            .await
        {
            Ok(block_hash) => {
                tracing::info!(
                    "Successfully responded to challenge {:?} in block {:?}",
                    challenge_id,
                    block_hash
                );
                ChallengeResponseResult::Success {
                    challenge_id,
                    block_hash,
                }
            }
            Err(e) => {
                // The chain rejects a response to a missing or expired
                // challenge at transaction validation, with an error that
                // does not name the cause. Re-read the challenge to detect a
                // missing one.
                if let Ok(None) = with_timeout(
                    "fetch_challenge",
                    self.config.read_timeout,
                    self.chain_client
                        .fetch_challenge(challenge.deadline, challenge.index),
                )
                .await
                {
                    tracing::info!(
                        "Challenge {:?} closed before the response landed",
                        challenge_id
                    );
                    return ChallengeResponseResult::ChallengeClosed { challenge_id };
                }
                tracing::error!("Failed to submit response: {}", e);
                let error = e.to_string();
                if matches!(e, ChallengeError::Rejected { .. }) {
                    self.rejections.insert(challenge_id, response);
                    ChallengeResponseResult::ResponseRejected {
                        challenge_id,
                        error,
                    }
                } else {
                    ChallengeResponseResult::SubmissionFailed {
                        challenge_id,
                        error,
                    }
                }
            }
        }
    }
}

/// Build the response to `challenge` from local storage, or the result to
/// report when that fails.
fn build_response(
    proof_source: &dyn ChallengeProofSource,
    challenge: &DetectedChallenge,
) -> Result<ChallengeResponse, ProofFailure> {
    // Step 1: Generate MMR proof (includes the leaf with data_root).
    // The challenged leaf_index is relative to the cited commitment's
    // start_seq, and the cited root may predate later commits or prunes,
    // so the proof is rebuilt for that exact commitment state.
    let mmr_proof = proof_source
        .get_mmr_proof_for_commitment(
            challenge.bucket_id,
            &challenge.commitment,
            challenge.target.leaf_index,
        )
        .map_err(|error| ProofFailure::Unprovable {
            what: "Failed to generate MMR proof",
            error,
        })?;

    // Step 2: a chunk index at or past the leaf's chunk count has no chunk
    // to prove, so the leaf's MMR proof alone answers it. Otherwise fetch
    // the chunk and its Merkle proof under the leaf's data_root.
    let Some(chunk_count) = mmr_proof.leaf.chunk_count() else {
        return Err(ProofFailure::Other(generation_failed(
            (challenge.deadline, challenge.index),
            format!("unknown leaf version {}", mmr_proof.leaf.leaf_version),
        )));
    };
    if challenge.target.chunk_index >= chunk_count {
        return Ok(ChallengeResponse::ChunkOutOfRange { mmr_proof });
    }
    let (chunk_data, chunk_proof) = proof_source
        .get_chunk_at_index(mmr_proof.leaf.data_root, challenge.target.chunk_index)
        .map_err(|error| ProofFailure::Unprovable {
            what: "Failed to get chunk data",
            error,
        })?;
    Ok(ChallengeResponse::Proof {
        chunk_data,
        mmr_proof,
        chunk_proof,
    })
}

/// Log `error` and report it as [`ChallengeResponseResult::ProofGenerationFailed`].
fn generation_failed(challenge_id: (u32, u16), error: String) -> ChallengeResponseResult {
    tracing::error!("Failed to answer challenge {challenge_id:?}: {error}");
    ChallengeResponseResult::ProofGenerationFailed {
        challenge_id,
        error,
    }
}

/// Log a proof-gathering failure and map it to the result to report, at a
/// level that matches what the failure means: [`ChallengeError::risks_slashing`]
/// failures are an emergency (the stake is on the line at `deadline`
/// regardless of which step failed), everything else is a routine failure
/// the retry scan after `retry_interval` handles.
fn proof_failure(
    challenge: &DetectedChallenge,
    what: &str,
    e: &ChallengeError,
) -> ChallengeResponseResult {
    let challenge_id = (challenge.deadline, challenge.index);
    macro_rules! log {
        ($level:ident) => {
            tracing::$level!(
                bucket_id = challenge.bucket_id,
                leaf_index = challenge.target.leaf_index,
                chunk_index = challenge.target.chunk_index,
                deadline = challenge.deadline,
                "{what}: {e}"
            )
        };
    }
    if e.risks_slashing() {
        log!(error);
        ChallengeResponseResult::DataNotFound {
            challenge_id,
            bucket_id: challenge.bucket_id,
            leaf_index: challenge.target.leaf_index,
        }
    } else {
        log!(warn);
        ChallengeResponseResult::ProofGenerationFailed {
            challenge_id,
            error: e.to_string(),
        }
    }
}

/// Completes at `time`. With `None` it never completes: the `select!` arm
/// that awaits it is then inactive, and the loop continues on its other
/// arms.
async fn wait_until(time: Option<Instant>) {
    match time {
        Some(time) => tokio::time::sleep_until(time).await,
        None => std::future::pending().await,
    }
}

/// Run the chain read `fut` under `budget`, mapping expiry to
/// [`ChallengeError::Chain`] naming `what`.
async fn with_timeout<T>(
    what: &'static str,
    budget: Duration,
    fut: impl std::future::Future<Output = Result<T, ChallengeError>>,
) -> Result<T, ChallengeError> {
    tokio::time::timeout(budget, fut).await.unwrap_or_else(|_| {
        Err(ChallengeError::Chain {
            reason: format!("{what}: no answer within {budget:?}"),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;
    use storage_primitives::{MmrLeaf, DEFAULT_CHUNK_SIZE, LEAF_VERSION};

    fn data_root() -> H256 {
        H256::repeat_byte(0xda)
    }

    fn challenge(index: u16) -> DetectedChallenge {
        DetectedChallenge {
            bucket_id: 5,
            deadline: 100,
            index,
            commitment: Commitment {
                mmr_root: H256::repeat_byte(0x11),
                start_seq: 0,
                leaf_count: 8,
            },
            target: ChunkLocation {
                leaf_index: 7,
                chunk_index: 3,
            },
        }
    }

    /// What a proof lookup does when the responder asks for it.
    #[derive(Clone, Copy)]
    enum Lookup {
        /// The data is there.
        Found,
        /// The data is there, with chunk bytes that differ from `Found`.
        OtherBytes,
        /// The data is provably absent - the slashing case.
        Missing,
        /// The backend itself failed; the data may well still be there.
        BackendFailed,
    }

    struct MockProofSource {
        mmr: Lookup,
        chunk: Lookup,
    }

    impl ChallengeProofSource for MockProofSource {
        fn get_mmr_proof_for_commitment(
            &self,
            bucket_id: BucketId,
            _commitment: &Commitment,
            leaf_index: u64,
        ) -> Result<MmrProof, ChallengeError> {
            let target = ProofTarget::MmrLeaf {
                bucket_id,
                leaf_index,
            };
            match self.mmr {
                // Four chunks, so the challenged chunk index 3 is in range.
                Lookup::Found | Lookup::OtherBytes => Ok(MmrProof {
                    leaf: MmrLeaf {
                        leaf_version: LEAF_VERSION,
                        data_root: data_root(),
                        data_size: 4 * u64::from(DEFAULT_CHUNK_SIZE),
                    },
                    items: vec![H256::repeat_byte(0x22)],
                }),
                Lookup::Missing => Err(ChallengeError::ProofDataMissing { target }),
                Lookup::BackendFailed => Err(ChallengeError::Storage {
                    reason: "rocksdb read failed".to_string(),
                }),
            }
        }

        fn get_chunk_at_index(
            &self,
            data_root: H256,
            chunk_index: u64,
        ) -> Result<(Vec<u8>, Vec<H256>), ChallengeError> {
            let target = ProofTarget::Chunk {
                data_root,
                chunk_index,
            };
            match self.chunk {
                Lookup::Found => Ok((b"chunk bytes".to_vec(), vec![H256::repeat_byte(0x33)])),
                Lookup::OtherBytes => {
                    Ok((b"other chunk bytes".to_vec(), vec![H256::repeat_byte(0x33)]))
                }
                Lookup::Missing => Err(ChallengeError::ProofDataMissing { target }),
                Lookup::BackendFailed => Err(ChallengeError::Storage {
                    reason: "chunk file unreadable".to_string(),
                }),
            }
        }
    }

    /// Records every submitted response; the chain accepts all of them
    /// unless `reject_dispatch` or `transport_failures` is set.
    #[derive(Default)]
    struct MockChainClient {
        submitted: Mutex<Vec<(u32, u16)>>,
        /// Every response fails at dispatch.
        reject_dispatch: bool,
        /// Number of submissions that fail before the chain judges them.
        transport_failures: AtomicUsize,
        /// Challenge 1 is open: a scan lists it and `fetch_challenge` finds
        /// any index.
        challenge_open: bool,
        scans: AtomicUsize,
        /// Kind `fetch_challenge_kind` reports; `None` reads as a challenge
        /// that is gone.
        kind: Option<ChallengeKind>,
        /// `start_seq` of the bucket's snapshot; `None` reads as no snapshot.
        snapshot_start_seq: Option<u64>,
        /// Reading the challenge kind fails.
        kind_read_fails: bool,
        /// Reading the bucket snapshot fails.
        snapshot_read_fails: bool,
        /// The responses the chain received, in order.
        responses: Mutex<Vec<ChallengeResponse>>,
    }

    #[async_trait::async_trait]
    impl ChallengeChainClient for MockChainClient {
        async fn poll_challenges(&self) -> Result<Vec<DetectedChallenge>, ChallengeError> {
            self.scans.fetch_add(1, Ordering::SeqCst);
            Ok(self
                .challenge_open
                .then(|| challenge(1))
                .into_iter()
                .collect())
        }

        async fn fetch_challenge(
            &self,
            _deadline: u32,
            index: u16,
        ) -> Result<Option<DetectedChallenge>, ChallengeError> {
            Ok(self.challenge_open.then(|| challenge(index)))
        }

        async fn fetch_challenge_kind(
            &self,
            _deadline: u32,
            _index: u16,
        ) -> Result<Option<ChallengeKind>, ChallengeError> {
            if self.kind_read_fails {
                return Err(ChallengeError::Chain {
                    reason: "state read failed".to_string(),
                });
            }
            Ok(self.kind)
        }

        async fn fetch_snapshot_start_seq(
            &self,
            _bucket_id: BucketId,
        ) -> Result<Option<u64>, ChallengeError> {
            if self.snapshot_read_fails {
                return Err(ChallengeError::Chain {
                    reason: "state read failed".to_string(),
                });
            }
            Ok(self.snapshot_start_seq)
        }

        async fn submit_response(
            &self,
            challenge_id: (u32, u16),
            response: ChallengeResponse,
        ) -> Result<H256, ChallengeError> {
            self.responses.lock().expect("lock").push(response);
            self.submitted.lock().expect("lock").push(challenge_id);
            let transport_failed = self
                .transport_failures
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                    left.checked_sub(1)
                })
                .is_ok();
            if transport_failed {
                return Err(ChallengeError::Chain {
                    reason: "connection reset".to_string(),
                });
            }
            if self.reject_dispatch {
                return Err(ChallengeError::Rejected {
                    reason: "proof did not verify".to_string(),
                });
            }
            Ok(H256::repeat_byte(0xbb))
        }
    }

    /// The first MMR read fails in the backend; later reads find the data.
    #[derive(Default)]
    struct FailsOnce(AtomicBool);

    impl ChallengeProofSource for FailsOnce {
        fn get_mmr_proof_for_commitment(
            &self,
            bucket_id: BucketId,
            commitment: &Commitment,
            leaf_index: u64,
        ) -> Result<MmrProof, ChallengeError> {
            let mmr = if self.0.swap(true, Ordering::SeqCst) {
                Lookup::Found
            } else {
                Lookup::BackendFailed
            };
            MockProofSource {
                mmr,
                chunk: Lookup::Found,
            }
            .get_mmr_proof_for_commitment(bucket_id, commitment, leaf_index)
        }

        fn get_chunk_at_index(
            &self,
            data_root: H256,
            chunk_index: u64,
        ) -> Result<(Vec<u8>, Vec<H256>), ChallengeError> {
            MockProofSource {
                mmr: Lookup::Found,
                chunk: Lookup::Found,
            }
            .get_chunk_at_index(data_root, chunk_index)
        }
    }

    /// Finds the data once the test sends on `release`, or drops the sender.
    /// Counts the MMR reads.
    struct SlowProofSource {
        release: Mutex<std::sync::mpsc::Receiver<()>>,
        mmr_reads: AtomicUsize,
    }

    impl ChallengeProofSource for SlowProofSource {
        fn get_mmr_proof_for_commitment(
            &self,
            bucket_id: BucketId,
            commitment: &Commitment,
            leaf_index: u64,
        ) -> Result<MmrProof, ChallengeError> {
            self.mmr_reads.fetch_add(1, Ordering::SeqCst);
            self.release.lock().expect("lock").recv().ok();
            MockProofSource {
                mmr: Lookup::Found,
                chunk: Lookup::Found,
            }
            .get_mmr_proof_for_commitment(bucket_id, commitment, leaf_index)
        }

        fn get_chunk_at_index(
            &self,
            data_root: H256,
            chunk_index: u64,
        ) -> Result<(Vec<u8>, Vec<H256>), ChallengeError> {
            MockProofSource {
                mmr: Lookup::Found,
                chunk: Lookup::Found,
            }
            .get_chunk_at_index(data_root, chunk_index)
        }
    }

    /// Starts a responder for `chain` with `poll_interval` zero (no periodic
    /// scan), sends it a `ChallengeCreated` event for challenge 1, waits
    /// `wait`, and returns the results the responder reported.
    async fn results_after_event(
        proof_source: Arc<dyn ChallengeProofSource>,
        chain: Arc<MockChainClient>,
        wait: Duration,
    ) -> Vec<ChallengeResponseResult> {
        let provider = AccountId32::new([1u8; 32]);
        let responder = ChallengeResponder::new(
            ChallengeResponderConfig {
                poll_interval: Duration::ZERO,
                ..ChallengeResponderConfig::new(provider.clone())
            },
            proof_source,
            Box::new(chain),
        );
        let results = Arc::new(Mutex::new(Vec::new()));
        let sink = results.clone();
        let (events_tx, events_rx) = broadcast::channel(16);
        let handle = responder.start(
            events_rx,
            Some(Arc::new(move |result: ChallengeResponseResult| {
                sink.lock().expect("lock").push(result)
            })),
        );
        events_tx
            .send(BlockEvent::ChallengeCreated {
                deadline: 100,
                index: 1,
                bucket_id: 5,
                provider,
            })
            .expect("send");
        tokio::time::sleep(wait).await;
        handle.stop().await.expect("responder task");
        let reported = results.lock().expect("lock").clone();
        reported
    }

    /// Runs `respond_to_challenge` against `mmr` and `chunk` lookups, and
    /// returns the result with the responses the chain received.
    async fn respond(
        mmr: Lookup,
        chunk: Lookup,
        c: &DetectedChallenge,
    ) -> (ChallengeResponseResult, Vec<(u32, u16)>) {
        let chain = Arc::new(MockChainClient::default());
        let mut responder = ChallengeResponder::new(
            ChallengeResponderConfig::new(AccountId32::new([1u8; 32])),
            Arc::new(MockProofSource { mmr, chunk }),
            Box::new(chain.clone()),
        );
        let result = responder.respond_to_challenge(c).await;
        let submitted = chain.submitted.lock().expect("lock").clone();
        (result, submitted)
    }

    /// The slashing case: `DataNotFound` for exactly `c`, and nothing sent
    /// to the chain.
    fn assert_data_not_found(
        result: &ChallengeResponseResult,
        submitted: &[(u32, u16)],
        c: &DetectedChallenge,
    ) {
        assert!(
            matches!(
                result,
                ChallengeResponseResult::DataNotFound { challenge_id, bucket_id, leaf_index }
                    if *challenge_id == (c.deadline, c.index)
                        && *bucket_id == c.bucket_id
                        && *leaf_index == c.target.leaf_index
            ),
            "unexpected result: {result:?}"
        );
        assert!(submitted.is_empty());
    }

    /// A chain whose first scan (unless `scan_stalled` starts true) and
    /// first read of challenge index 1 never return. Later scans find
    /// challenge 1; every index reads as open.
    #[derive(Default)]
    struct StallingChainClient {
        inner: MockChainClient,
        scan_stalled: AtomicBool,
        read_stalled: AtomicBool,
        scans: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl ChallengeChainClient for StallingChainClient {
        async fn poll_challenges(&self) -> Result<Vec<DetectedChallenge>, ChallengeError> {
            self.scans.fetch_add(1, Ordering::SeqCst);
            if !self.scan_stalled.swap(true, Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            Ok(vec![challenge(1)])
        }

        async fn fetch_challenge(
            &self,
            _deadline: u32,
            index: u16,
        ) -> Result<Option<DetectedChallenge>, ChallengeError> {
            if index == 1 && !self.read_stalled.swap(true, Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            Ok(Some(challenge(index)))
        }

        async fn fetch_challenge_kind(
            &self,
            deadline: u32,
            index: u16,
        ) -> Result<Option<ChallengeKind>, ChallengeError> {
            self.inner.fetch_challenge_kind(deadline, index).await
        }

        async fn fetch_snapshot_start_seq(
            &self,
            bucket_id: BucketId,
        ) -> Result<Option<u64>, ChallengeError> {
            self.inner.fetch_snapshot_start_seq(bucket_id).await
        }

        async fn submit_response(
            &self,
            challenge_id: (u32, u16),
            response: ChallengeResponse,
        ) -> Result<H256, ChallengeError> {
            self.inner.submit_response(challenge_id, response).await
        }
    }

    /// With the periodic scan off (`poll_interval` zero), a stalled scan and
    /// a stalled read time out, the next challenge is still answered, and a
    /// retry scan answers the challenge whose read stalled.
    #[tokio::test(start_paused = true)]
    async fn stalled_chain_reads_time_out_and_are_retried() {
        let chain = Arc::new(StallingChainClient::default());
        let provider = AccountId32::new([1u8; 32]);
        let responder = ChallengeResponder::new(
            ChallengeResponderConfig {
                poll_interval: Duration::ZERO,
                ..ChallengeResponderConfig::new(provider.clone())
            },
            Arc::new(MockProofSource {
                mmr: Lookup::Found,
                chunk: Lookup::Found,
            }),
            Box::new(chain.clone()),
        );
        let (events_tx, events_rx) = broadcast::channel(16);
        let handle = responder.start(events_rx, None);
        let created = |index| BlockEvent::ChallengeCreated {
            deadline: 100,
            index,
            bucket_id: 5,
            provider: provider.clone(),
        };

        // A scan that never returns, then a challenge read that never returns.
        events_tx
            .send(BlockEvent::Resubscribed { at_block: 1 })
            .expect("send");
        events_tx.send(created(1)).expect("send");
        events_tx.send(created(2)).expect("send");

        for _ in 0..1_000 {
            if chain.inner.submitted.lock().expect("lock").len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        assert_eq!(
            *chain.inner.submitted.lock().expect("lock"),
            vec![(100, 2), (100, 1)]
        );
        handle.stop().await.expect("responder task");
    }

    /// With the periodic scan off (`poll_interval` zero) and no other
    /// failure, a read that stalls is retried by one scan, and no scan
    /// follows the success.
    #[tokio::test(start_paused = true)]
    async fn stalled_event_read_is_retried_by_one_scan() {
        let chain = Arc::new(StallingChainClient {
            scan_stalled: AtomicBool::new(true),
            ..Default::default()
        });
        let provider = AccountId32::new([1u8; 32]);
        let config = ChallengeResponderConfig {
            poll_interval: Duration::ZERO,
            ..ChallengeResponderConfig::new(provider.clone())
        };
        let retry_interval = config.retry_interval;
        let responder = ChallengeResponder::new(
            config,
            Arc::new(MockProofSource {
                mmr: Lookup::Found,
                chunk: Lookup::Found,
            }),
            Box::new(chain.clone()),
        );
        let (events_tx, events_rx) = broadcast::channel(16);
        let handle = responder.start(events_rx, None);

        events_tx
            .send(BlockEvent::ChallengeCreated {
                deadline: 100,
                index: 1,
                bucket_id: 5,
                provider,
            })
            .expect("send");
        for _ in 0..1_000 {
            if !chain.inner.submitted.lock().expect("lock").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        tokio::time::sleep(10 * retry_interval).await;

        assert_eq!(*chain.inner.submitted.lock().expect("lock"), vec![(100, 1)]);
        assert_eq!(chain.scans.load(Ordering::SeqCst), 1);
        handle.stop().await.expect("responder task");
    }

    /// `proof_timeout` limits how long one attempt waits for a proof, not
    /// whether the proof is used: a later attempt waits for the same task
    /// and submits its result. Otherwise a provider whose proof takes longer
    /// than `proof_timeout` never answers and loses its stake.
    #[tokio::test]
    async fn proof_slower_than_proof_timeout_is_submitted_by_a_later_attempt() {
        let (release, gate) = std::sync::mpsc::channel();
        let source = Arc::new(SlowProofSource {
            release: Mutex::new(gate),
            mmr_reads: AtomicUsize::new(0),
        });
        let chain = Arc::new(MockChainClient::default());
        let mut responder = ChallengeResponder::new(
            ChallengeResponderConfig {
                proof_timeout: Duration::from_millis(10),
                ..ChallengeResponderConfig::new(AccountId32::new([1u8; 32]))
            },
            source.clone(),
            Box::new(chain.clone()),
        );

        let first = responder.respond_to_challenge(&challenge(1)).await;
        assert!(
            matches!(first, ChallengeResponseResult::ProofGenerationFailed { .. }),
            "unexpected result: {first:?}"
        );
        assert!(chain.submitted.lock().expect("lock").is_empty());

        release.send(()).expect("release");
        let mut later = responder.respond_to_challenge(&challenge(1)).await;
        for _ in 0..1_000 {
            if !later.is_retryable() {
                break;
            }
            later = responder.respond_to_challenge(&challenge(1)).await;
        }

        assert!(
            matches!(later, ChallengeResponseResult::Success { .. }),
            "unexpected result: {later:?}"
        );
        assert_eq!(*chain.submitted.lock().expect("lock"), vec![(100, 1)]);
        assert_eq!(source.mmr_reads.load(Ordering::SeqCst), 1);
    }

    /// A response that fails at dispatch pays its fee each time, so it does
    /// not schedule a retry scan.
    #[tokio::test(start_paused = true)]
    async fn rejected_response_does_not_schedule_a_retry_scan() {
        let chain = Arc::new(MockChainClient {
            reject_dispatch: true,
            challenge_open: true,
            ..Default::default()
        });
        let config = ChallengeResponderConfig::new(AccountId32::new([1u8; 32]));

        let results = results_after_event(
            Arc::new(MockProofSource {
                mmr: Lookup::Found,
                chunk: Lookup::Found,
            }),
            chain.clone(),
            10 * config.retry_interval,
        )
        .await;

        assert!(
            matches!(
                results[..],
                [ChallengeResponseResult::ResponseRejected { .. }]
            ),
            "unexpected results: {results:?}"
        );
        assert_eq!(chain.scans.load(Ordering::SeqCst), 0);
    }

    /// A response that failed at dispatch fails the same way again and pays
    /// its fee again, so later scans do not resubmit it while the proof data
    /// is unchanged.
    #[tokio::test(start_paused = true)]
    async fn scans_do_not_resubmit_a_rejected_response() {
        let chain = Arc::new(MockChainClient {
            reject_dispatch: true,
            challenge_open: true,
            ..Default::default()
        });
        let config = ChallengeResponderConfig::new(AccountId32::new([1u8; 32]));
        let poll_interval = config.poll_interval;
        let responder = ChallengeResponder::new(
            config,
            Arc::new(MockProofSource {
                mmr: Lookup::Found,
                chunk: Lookup::Found,
            }),
            Box::new(chain.clone()),
        );
        let (_events_tx, events_rx) = broadcast::channel(16);
        let handle = responder.start(events_rx, None);

        tokio::time::sleep(10 * poll_interval).await;
        handle.stop().await.expect("responder task");

        assert!(chain.scans.load(Ordering::SeqCst) > 1);
        assert_eq!(*chain.submitted.lock().expect("lock"), vec![(100, 1)]);
    }

    /// After the operator restores the proof data, the response differs from
    /// the one the chain rejected, and submitting it can still prevent the
    /// slash.
    #[tokio::test]
    async fn response_that_differs_from_the_rejected_one_is_submitted() {
        let chain = Arc::new(MockChainClient {
            reject_dispatch: true,
            challenge_open: true,
            ..Default::default()
        });
        let mut responder = ChallengeResponder::new(
            ChallengeResponderConfig::new(AccountId32::new([1u8; 32])),
            Arc::new(MockProofSource {
                mmr: Lookup::Found,
                chunk: Lookup::Found,
            }),
            Box::new(chain.clone()),
        );

        responder.respond_to_challenge(&challenge(1)).await;
        responder.respond_to_challenge(&challenge(1)).await;
        assert_eq!(chain.submitted.lock().expect("lock").len(), 1);

        responder.proof_source = Arc::new(MockProofSource {
            mmr: Lookup::Found,
            chunk: Lookup::OtherBytes,
        });
        responder.respond_to_challenge(&challenge(1)).await;
        assert_eq!(chain.submitted.lock().expect("lock").len(), 2);
    }

    /// With the periodic scan off (`poll_interval` zero), nothing else
    /// answers a challenge whose proof failed in the storage backend. The
    /// retry scan answers it before the deadline.
    #[tokio::test(start_paused = true)]
    async fn failed_proof_is_retried_without_the_periodic_scan() {
        let chain = Arc::new(MockChainClient {
            challenge_open: true,
            ..Default::default()
        });
        let config = ChallengeResponderConfig::new(AccountId32::new([1u8; 32]));

        let results = results_after_event(
            Arc::new(FailsOnce::default()),
            chain,
            10 * config.retry_interval,
        )
        .await;

        assert!(
            matches!(
                results[..],
                [
                    ChallengeResponseResult::ProofGenerationFailed { .. },
                    ChallengeResponseResult::Success { .. }
                ]
            ),
            "unexpected results: {results:?}"
        );
    }

    /// With the periodic scan off (`poll_interval` zero), nothing else
    /// resubmits a response whose submission failed before the chain judged
    /// it. The retry scan submits it again.
    #[tokio::test(start_paused = true)]
    async fn failed_submission_is_retried_without_the_periodic_scan() {
        let chain = Arc::new(MockChainClient {
            challenge_open: true,
            transport_failures: AtomicUsize::new(1),
            ..Default::default()
        });
        let config = ChallengeResponderConfig::new(AccountId32::new([1u8; 32]));

        let results = results_after_event(
            Arc::new(MockProofSource {
                mmr: Lookup::Found,
                chunk: Lookup::Found,
            }),
            chain,
            10 * config.retry_interval,
        )
        .await;

        assert!(
            matches!(
                results[..],
                [
                    ChallengeResponseResult::SubmissionFailed { .. },
                    ChallengeResponseResult::Success { .. }
                ]
            ),
            "unexpected results: {results:?}"
        );
    }

    #[tokio::test]
    async fn missing_mmr_leaf_reports_data_not_found_and_submits_nothing() {
        let c = challenge(1);

        let (result, submitted) = respond(Lookup::Missing, Lookup::Found, &c).await;

        assert_data_not_found(&result, &submitted, &c);
    }

    #[tokio::test]
    async fn missing_chunk_reports_data_not_found_rather_than_a_retryable_failure() {
        // The MMR leaf is intact but the chunk under it is gone: still the
        // slashing case, and reporting it as retryable would have the operator
        // wait for a scan that can never succeed.
        let c = challenge(2);

        let (result, submitted) = respond(Lookup::Found, Lookup::Missing, &c).await;

        assert_data_not_found(&result, &submitted, &c);
    }

    #[tokio::test]
    async fn storage_backend_failure_reports_proof_generation_failed_not_data_loss() {
        let c = challenge(3);

        let (result, submitted) = respond(Lookup::BackendFailed, Lookup::Found, &c).await;

        assert!(
            matches!(
                result,
                ChallengeResponseResult::ProofGenerationFailed { challenge_id, ref error }
                    if challenge_id == (100, 3) && error.contains("storage backend unavailable")
            ),
            "unexpected result: {result:?}"
        );
        assert!(submitted.is_empty());
    }

    /// Runs `respond_to_challenge` for `c` on a chain with the given kind
    /// and snapshot; the proof lookups fail with `mmr`.
    async fn respond_on_chain(
        mmr: Lookup,
        chain: MockChainClient,
        c: &DetectedChallenge,
    ) -> (ChallengeResponseResult, Arc<MockChainClient>) {
        let chain = Arc::new(chain);
        let mut responder = ChallengeResponder::new(
            ChallengeResponderConfig::new(AccountId32::new([1u8; 32])),
            Arc::new(MockProofSource {
                mmr,
                chunk: Lookup::Found,
            }),
            Box::new(chain.clone()),
        );
        let result = responder.respond_to_challenge(c).await;
        (result, chain)
    }

    fn deleted_chain(kind: ChallengeKind, snapshot_start_seq: Option<u64>) -> MockChainClient {
        MockChainClient {
            kind: Some(kind),
            snapshot_start_seq,
            ..Default::default()
        }
    }

    /// Design v2.9: a provider answers a challenge on data a deletion removed
    /// with `Deleted`, which the chain checks against the bucket snapshot.
    #[tokio::test]
    async fn leaf_below_the_snapshot_start_is_answered_with_deleted() {
        // The challenge targets seq 0 + leaf 7; the snapshot starts at 8.
        let c = challenge(1);

        let (result, chain) = respond_on_chain(
            Lookup::Missing,
            deleted_chain(ChallengeKind::Checkpoint, Some(8)),
            &c,
        )
        .await;

        assert!(
            matches!(result, ChallengeResponseResult::Success { .. }),
            "unexpected result: {result:?}"
        );
        assert_eq!(
            *chain.responses.lock().expect("lock"),
            vec![ChallengeResponse::Deleted]
        );
    }

    #[tokio::test]
    async fn leaf_at_the_snapshot_start_is_not_deleted() {
        // Seq 7 is the first leaf the snapshot keeps.
        let c = challenge(1);

        let (result, chain) = respond_on_chain(
            Lookup::Missing,
            deleted_chain(ChallengeKind::Checkpoint, Some(7)),
            &c,
        )
        .await;

        assert_data_not_found(&result, &chain.submitted.lock().expect("lock"), &c);
    }

    #[tokio::test]
    async fn offchain_challenge_below_the_snapshot_start_is_answered_with_deleted() {
        let c = challenge(1);

        let (_, chain) = respond_on_chain(
            Lookup::Missing,
            deleted_chain(ChallengeKind::Offchain, Some(8)),
            &c,
        )
        .await;

        assert_eq!(
            *chain.responses.lock().expect("lock"),
            vec![ChallengeResponse::Deleted]
        );
    }

    #[tokio::test]
    async fn replica_challenge_is_never_answered_with_deleted() {
        // The chain rejects `Deleted` for a replica challenge.
        let c = challenge(1);

        let (result, chain) = respond_on_chain(
            Lookup::Missing,
            deleted_chain(ChallengeKind::Replica, Some(8)),
            &c,
        )
        .await;

        assert_data_not_found(&result, &chain.submitted.lock().expect("lock"), &c);
    }

    #[tokio::test]
    async fn challenge_that_is_gone_needs_no_deleted_response() {
        let c = challenge(1);

        let (result, chain) = respond_on_chain(
            Lookup::Missing,
            MockChainClient {
                snapshot_start_seq: Some(8),
                ..Default::default()
            },
            &c,
        )
        .await;

        assert_data_not_found(&result, &chain.submitted.lock().expect("lock"), &c);
    }

    #[tokio::test]
    async fn bucket_without_a_snapshot_is_not_deleted() {
        let c = challenge(1);

        let (result, chain) = respond_on_chain(
            Lookup::Missing,
            deleted_chain(ChallengeKind::Checkpoint, None),
            &c,
        )
        .await;

        assert_data_not_found(&result, &chain.submitted.lock().expect("lock"), &c);
    }

    #[tokio::test]
    async fn failed_kind_read_is_retryable_and_submits_nothing() {
        let c = challenge(1);

        let (result, chain) = respond_on_chain(
            Lookup::Missing,
            MockChainClient {
                kind_read_fails: true,
                snapshot_start_seq: Some(8),
                ..Default::default()
            },
            &c,
        )
        .await;

        assert_state_read_failed(&result);
        assert!(chain.submitted.lock().expect("lock").is_empty());
    }

    #[tokio::test]
    async fn failed_snapshot_read_is_retryable_and_submits_nothing() {
        let c = challenge(1);

        let (result, chain) = respond_on_chain(
            Lookup::Missing,
            MockChainClient {
                kind: Some(ChallengeKind::Checkpoint),
                snapshot_read_fails: true,
                ..Default::default()
            },
            &c,
        )
        .await;

        assert_state_read_failed(&result);
        assert!(chain.submitted.lock().expect("lock").is_empty());
    }

    fn assert_state_read_failed(result: &ChallengeResponseResult) {
        assert!(
            matches!(
                result,
                ChallengeResponseResult::ProofGenerationFailed { challenge_id, error }
                    if *challenge_id == (100, 1) && error.contains("state read failed")
            ),
            "unexpected result: {result:?}"
        );
    }

    #[tokio::test]
    async fn intact_data_is_proven_even_below_the_snapshot_start() {
        let c = challenge(1);

        let (_, chain) = respond_on_chain(
            Lookup::Found,
            deleted_chain(ChallengeKind::Checkpoint, Some(8)),
            &c,
        )
        .await;

        assert!(matches!(
            chain.responses.lock().expect("lock").as_slice(),
            [ChallengeResponse::Proof { .. }]
        ));
    }
}
