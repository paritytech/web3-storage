// SPDX-License-Identifier: Apache-2.0

//! Challenger Client - For third parties verifying data integrity.
//!
//! This client provides operations for:
//! - Monitoring provider performance
//! - Creating challenges to verify data availability
//! - Resolving expired challenges (the deposit comes back; there is no reward)
//! - Automated challenge strategies

use crate::base::{BaseClient, ClientConfig, ClientError, ClientResult};
use crate::convert;
use crate::substrate::{extrinsics, fetch_bucket, fetch_current_anchor_block, SubstrateClient};
use crate::Signer;
use sp_runtime::AccountId32;
use storage_primitives::{AgreementId, BucketId, ChunkLocation, Commitment};
use storage_subxt::api;
use storage_subxt::api::runtime_types::pallet_storage_provider::runtime_api::ProviderInfoResponse;
use storage_subxt::api::runtime_types::pallet_storage_provider::types::ProviderRole;
use storage_subxt::api::storage_provider::events::ChallengeCreated;
use subxt::extrinsics::ExtrinsicEvents;
use subxt::PolkadotConfig;

/// Client for challengers (third parties who verify data integrity).
pub struct ChallengerClient {
    base: BaseClient,
    signer: Signer,
}

/// Top of the reputation scale, mirroring
/// `pallet_storage_provider::ProviderStats::reputation`, which returns
/// 0..=100. Not importable: this crate depends on the generated bindings
/// rather than on the pallet.
const REPUTATION_SCALE_MAX: u8 = 100;

impl ChallengerClient {
    /// Create a new challenger client. `signer` submits every extrinsic and
    /// identifies the challenger account.
    pub fn new(config: ClientConfig, signer: Signer) -> ClientResult<Self> {
        Ok(Self {
            base: BaseClient::new(config)?,
            signer,
        })
    }

    /// The challenger account: the signer's public key.
    fn challenger_account(&self) -> AccountId32 {
        AccountId32::new(self.signer.keypair().public_key().0)
    }

    /// Create with default configuration.
    pub fn with_defaults(signer: Signer) -> ClientResult<Self> {
        Self::new(ClientConfig::default(), signer)
    }

    /// Connect to the blockchain and install the signer. Must be called before
    /// any on-chain operations.
    pub async fn connect(&mut self) -> ClientResult<()> {
        self.base.connect_chain().await?;
        self.base.set_signer(self.signer.clone())
    }

    // ═════════════════════════════════════════════════════════════════════════
    // Challenge Operations
    // ═════════════════════════════════════════════════════════════════════════

    /// Challenge a provider based on the on-chain checkpoint.
    ///
    /// This is the safest challenge mode - uses the canonical snapshot
    /// that's already on-chain. No off-chain signature needed.
    ///
    /// # Parameters
    /// - `bucket_id`: Bucket to challenge
    /// - `provider`: Provider to challenge
    /// - `target`: Which leaf + chunk within the MMR to challenge
    ///
    /// # Example
    /// ```no_run
    /// # use storage_client::{ChallengerClient, ChunkLocation, Signer};
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let client = ChallengerClient::with_defaults(Signer::from_seed("//Alice")?)?;
    ///
    /// // Challenge a random chunk
    /// let bucket_id = 1;
    /// let provider = "5FHneW46...".to_string();
    /// let leaf_index = 5;
    /// let chunk_index = 123;
    ///
    /// client.challenge_checkpoint(bucket_id, provider, ChunkLocation { leaf_index, chunk_index }).await?;
    /// println!("Challenge created!");
    /// # Ok(())
    /// # }
    /// ```
    pub async fn challenge_checkpoint(
        &self,
        bucket_id: BucketId,
        provider: String,
        target: ChunkLocation,
    ) -> ClientResult<ChallengeId> {
        let chain = self.base.chain()?;

        tracing::info!(
            "Challenging {} on bucket {} checkpoint (leaf {}, chunk {})",
            provider,
            bucket_id,
            target.leaf_index,
            target.chunk_index
        );

        // Parse provider account
        let provider_account = SubstrateClient::parse_account(&provider)?;

        // Create and submit the extrinsic
        let tx = extrinsics::challenge_checkpoint(bucket_id, provider_account, target);

        // Wait for finalization and extract challenge ID from events
        let events = chain.submit(&tx).await?;

        let challenge_id = Self::extract_challenge_id(&events)?;
        tracing::info!(
            "Challenge created: deadline={}, index={}",
            challenge_id.deadline,
            challenge_id.index
        );

        Ok(challenge_id)
    }

    /// Challenge a provider using their off-chain commitment signature.
    ///
    /// Use this for a leaf past the end of the bucket's snapshot, or for a
    /// bucket without a snapshot. The chain rejects a leaf that the snapshot
    /// covers (`LeafInSnapshot`): use the checkpoint challenge for it.
    /// You need to have obtained a signed commitment from the provider off-chain.
    ///
    /// # Parameters
    /// - `agreement_id`: The provider's agreement the commitment was signed
    ///   under, as returned with the signature
    ///   ([`CommitResponse::agreement_id`](crate::CommitResponse)). The
    ///   chain rejects the challenge once that agreement has ended.
    /// - `commitment`: The signed commitment; its `leaf_count` binds the proof
    ///   to `target.leaf_index` in `respond_to_challenge`.
    /// - `target`: Which leaf + chunk within that commitment to challenge
    /// - `provider_signature`: The provider's scheme-tagged signature on the
    ///   commitment, as returned by
    ///   [`CommitResponse::provider_signature`](crate::CommitResponse)
    pub async fn challenge_offchain(
        &self,
        bucket_id: BucketId,
        provider: String,
        agreement_id: AgreementId,
        commitment: Commitment,
        target: ChunkLocation,
        provider_signature: sp_runtime::MultiSignature,
    ) -> ClientResult<ChallengeId> {
        let chain = self.base.chain()?;

        tracing::info!(
            "Challenging {} on bucket {} using off-chain commitment (leaf {}, chunk {})",
            provider,
            bucket_id,
            target.leaf_index,
            target.chunk_index
        );

        // Parse provider account
        let provider_account = SubstrateClient::parse_account(&provider)?;

        // Create and submit the extrinsic
        let tx = extrinsics::challenge_offchain(
            bucket_id,
            provider_account,
            agreement_id,
            commitment,
            target,
            &provider_signature,
        );

        // Wait for finalization and extract challenge ID from events
        let events = chain.submit(&tx).await?;

        let challenge_id = Self::extract_challenge_id(&events)?;
        tracing::info!(
            "Off-chain challenge created: deadline={}, index={}",
            challenge_id.deadline,
            challenge_id.index
        );

        Ok(challenge_id)
    }

    /// Challenge a replica provider based on their last sync confirmation.
    ///
    /// Replicas confirm syncs on-chain; the chain uses their last confirmed
    /// MMR root as the commitment to challenge against.
    pub async fn challenge_replica(
        &self,
        bucket_id: BucketId,
        provider: String,
        target: ChunkLocation,
    ) -> ClientResult<ChallengeId> {
        let chain = self.base.chain()?;

        tracing::info!(
            "Challenging replica {} on bucket {} (leaf {}, chunk {})",
            provider,
            bucket_id,
            target.leaf_index,
            target.chunk_index
        );

        let provider_account = SubstrateClient::parse_account(&provider)?;
        let tx = extrinsics::challenge_replica(bucket_id, provider_account, target);

        let events = chain.submit(&tx).await?;

        let challenge_id = Self::extract_challenge_id(&events)?;
        tracing::info!(
            "Replica challenge created: deadline={}, index={}",
            challenge_id.deadline,
            challenge_id.index
        );

        Ok(challenge_id)
    }

    /// Slash the provider of a challenge that expired without a response.
    /// Anyone may call this; the challenger's deposit is refunded in full.
    pub async fn resolve_expired_challenge(&self, challenge_id: ChallengeId) -> ClientResult<()> {
        let chain = self.base.chain()?;
        let tx = extrinsics::resolve_expired_challenge((challenge_id.deadline, challenge_id.index));

        chain.submit(&tx).await?;

        tracing::info!(
            "Challenge resolved: deadline={}, index={}",
            challenge_id.deadline,
            challenge_id.index
        );
        Ok(())
    }

    /// Resolve every challenge this challenger opened whose deadline has
    /// passed. Returns the ids resolved; one that fails (for example because
    /// someone else resolved it first) is logged and skipped.
    pub async fn resolve_my_expired_challenges(&self) -> ClientResult<Vec<ChallengeId>> {
        let mut resolved = Vec::new();
        for challenge in self.list_my_challenges().await? {
            if challenge.status != ChallengeStatus::Expired {
                continue;
            }
            match self.resolve_expired_challenge(challenge.challenge_id).await {
                Ok(()) => resolved.push(challenge.challenge_id),
                Err(e) => tracing::warn!(
                    "resolve_expired_challenge(deadline={}, index={}) failed: {e}",
                    challenge.challenge_id.deadline,
                    challenge.challenge_id.index
                ),
            }
        }
        Ok(resolved)
    }

    /// Cancel an open challenge this account created. The deposit is released
    /// in full. Rejected with `NotChallengeCreator` for anyone else and
    /// `ChallengeNotFound` once the challenge was answered, cancelled or
    /// resolved.
    pub async fn cancel_challenge(&self, challenge_id: ChallengeId) -> ClientResult<()> {
        let chain = self.base.chain()?;
        let tx = extrinsics::cancel_challenge((challenge_id.deadline, challenge_id.index));

        chain.submit(&tx).await?;

        tracing::info!(
            "Challenge cancelled: deadline={}, index={}",
            challenge_id.deadline,
            challenge_id.index
        );
        Ok(())
    }

    // ═════════════════════════════════════════════════════════════════════════
    // Monitoring & Strategy
    // ═════════════════════════════════════════════════════════════════════════

    /// All open challenges created by this challenger, expired ones included.
    pub async fn list_my_challenges(&self) -> ClientResult<Vec<ChallengeInfo>> {
        let chain = self.base.chain()?;
        let challenger = convert::to_subxt_account(&self.challenger_account());

        let at = chain.at_current_block().await?;
        let anchor = fetch_current_anchor_block(&at).await?;

        let challenges = at
            .runtime_apis()
            .call(
                api::runtime_apis()
                    .storage_provider_api()
                    .challenger_challenges(challenger),
            )
            .await
            .map_err(|e| {
                ClientError::Chain(format!("challenger_challenges runtime API failed: {e}"))
            })?;

        Ok(challenges
            .into_iter()
            .filter_map(|c| {
                let provider = convert::account_from_runtime_api(&c.provider, "provider")?;
                Some(ChallengeInfo {
                    // The stable index is carried by the response, never
                    // derived from result position.
                    challenge_id: ChallengeId {
                        deadline: c.deadline,
                        index: c.index,
                    },
                    bucket_id: c.bucket_id,
                    provider: convert::account_hex(&provider),
                    deadline: c.deadline,
                    deposit: c.deposit,
                    status: challenge_status(c.deadline, anchor),
                })
            })
            .collect())
    }

    /// Analyze a provider to decide whether to challenge them.
    ///
    /// Queries on-chain stats (challenges received/failed, checkpoint age)
    /// and returns a recommendation.
    pub async fn analyze_provider(
        &self,
        bucket_id: BucketId,
        provider: String,
    ) -> ClientResult<ProviderAnalysis> {
        let chain = self.base.chain()?;
        let provider_account = SubstrateClient::parse_account(&provider)?;

        let at = chain.at_current_block().await?;

        let provider_info = at
            .runtime_apis()
            .call(
                api::runtime_apis()
                    .storage_provider_api()
                    .provider_info(convert::to_subxt_account(&provider_account)),
            )
            .await
            .map_err(|e| ClientError::Chain(format!("provider_info runtime API failed: {e}")))?;

        let (challenges_defended, challenges_failed, reputation) = if let Some(info) = provider_info
        {
            (
                info.stats
                    .challenges_received_authorized
                    .saturating_add(info.stats.challenges_received_public),
                info.stats.challenges_failed,
                info.stats.reputation,
            )
        } else {
            return Err(ClientError::Chain(format!("Provider {provider} not found")));
        };
        // Compute checkpoint age from bucket snapshot
        let last_checkpoint_age = {
            // `checkpoint_block` is on the pallet's anchor clock (relay
            // blocks), so measure the age on that clock, not the parachain
            // height.
            let anchor_block = fetch_current_anchor_block(&at).await?;

            if let Some(bucket) = fetch_bucket(&at, bucket_id).await? {
                let checkpoint_block = bucket
                    .snapshot
                    .map(|s| s.checkpoint_block)
                    .unwrap_or_default();

                anchor_block.saturating_sub(checkpoint_block)
            } else {
                0
            }
        };

        let total_resolved = challenges_defended.saturating_add(challenges_failed);
        let challenge_success_rate = if total_resolved == 0 {
            100.0
        } else {
            challenges_defended as f64 / total_resolved as f64 * 100.0
        };

        let recommendation = if reputation < 60 {
            ChallengeRecommendation::Challenge
        } else if reputation < 85 {
            ChallengeRecommendation::Monitor
        } else {
            ChallengeRecommendation::Skip
        };

        Ok(ProviderAnalysis {
            provider,
            reputation,
            last_checkpoint_age,
            challenge_success_rate,
            recommendation,
        })
    }

    /// Automated challenge strategy: find and challenge the providers of
    /// `bucket_id` with low reputation.
    ///
    /// Orders the bucket's providers by on-chain reputation, worst first, and
    /// submits challenges against the worst performers up to
    /// `max_challenges_per_round`: `challenge_checkpoint` for a primary,
    /// `challenge_replica` for a replica.
    pub async fn auto_challenge_strategy(
        &self,
        bucket_id: BucketId,
        min_reputation_threshold: u8,
        max_challenges_per_round: usize,
    ) -> ClientResult<Vec<ChallengeId>> {
        tracing::info!(
            "Running auto-challenge strategy: min_reputation={}, max_challenges={}",
            min_reputation_threshold,
            max_challenges_per_round
        );

        let chain = self.base.chain()?;
        chain.signer()?;

        let candidates = self
            .challenge_candidates(
                bucket_id,
                min_reputation_threshold,
                max_challenges_per_round,
            )
            .await?;

        let mut challenge_ids = Vec::new();

        for ChallengeCandidate { provider, call, .. } in &candidates {
            // A missing signer fails the call, not each candidate.

            // Challenge leaf 0, chunk 0 as a basic liveness check
            let target = ChunkLocation {
                leaf_index: 0,
                chunk_index: 0,
            };

            let submitted = match call {
                ChallengeCall::Checkpoint => {
                    chain
                        .submit(&extrinsics::challenge_checkpoint(
                            bucket_id,
                            provider.clone(),
                            target,
                        ))
                        .await
                }
                ChallengeCall::Replica => {
                    chain
                        .submit(&extrinsics::challenge_replica(
                            bucket_id,
                            provider.clone(),
                            target,
                        ))
                        .await
                }
            };

            match submitted {
                Ok(events) => match Self::extract_challenge_id(&events) {
                    Ok(id) => {
                        tracing::info!(
                            "Auto-challenge submitted for bucket {}: deadline={}, index={}",
                            bucket_id,
                            id.deadline,
                            id.index
                        );
                        challenge_ids.push(id);
                    }
                    Err(e) => tracing::warn!("Could not extract challenge ID: {e}"),
                },
                Err(e) => tracing::warn!("Challenge failed for bucket {bucket_id}: {e}"),
            }
        }

        Ok(challenge_ids)
    }

    // ═════════════════════════════════════════════════════════════════════════
    // Analytics
    // ═════════════════════════════════════════════════════════════════════════

    /// Providers of `bucket_id` whose reputation is below
    /// `max_reputation`, worst first. Returns at most `limit` candidates.
    ///
    /// `max_reputation` must be within the 0..=100 reputation scale.
    async fn challenge_candidates(
        &self,
        bucket_id: BucketId,
        max_reputation: u8,
        limit: usize,
    ) -> ClientResult<Vec<ChallengeCandidate>> {
        if max_reputation > REPUTATION_SCALE_MAX {
            return Err(ClientError::Config(format!(
                "max_reputation must be 0..={REPUTATION_SCALE_MAX}, got {max_reputation}"
            )));
        }

        let chain = self.base.chain()?;
        let at = chain.at_current_block().await?;

        let agreements = at
            .runtime_apis()
            .call(
                api::runtime_apis()
                    .storage_provider_api()
                    .bucket_agreements(bucket_id),
            )
            .await
            .map_err(|e| {
                ClientError::Chain(format!("bucket_agreements runtime API failed: {e}"))
            })?;

        let mut providers = Vec::with_capacity(agreements.len());

        for agreement in agreements {
            let Some(account) = convert::account_from_runtime_api(&agreement.provider, "provider")
            else {
                continue;
            };
            let info = at
                .runtime_apis()
                .call(
                    api::runtime_apis()
                        .storage_provider_api()
                        .provider_info(account),
                )
                .await
                .map_err(|e| {
                    ClientError::Chain(format!("provider_info runtime API failed: {e}"))
                })?;

            if let Some(info) = info {
                providers.push(((account, ChallengeCall::for_role(&agreement.role)), info));
            }
        }

        Ok(low_reputation_first(providers, max_reputation)
            .into_iter()
            .take(limit)
            .map(|((provider, call), info)| ChallengeCandidate {
                provider: convert::to_sp_account(&provider),
                call,
                stake: info.stake,
                challenges_defended: info
                    .stats
                    .challenges_received_authorized
                    .saturating_add(info.stats.challenges_received_public),
                challenges_failed: info.stats.challenges_failed,
            })
            .collect())
    }

    /// Providers worth challenging, most likely to fail first; ties go to
    /// the larger stake (more at risk). A challenge is a check on the
    /// provider — a successful one refunds the deposit and pays no reward.
    ///
    /// Only providers of `bucket_id` are considered. `max_reputation`
    /// bounds eligibility: a provider qualifies when its reputation is
    /// strictly below it.
    pub async fn find_challenge_targets(
        &self,
        bucket_id: BucketId,
        max_reputation: u8,
        limit: usize,
    ) -> ClientResult<Vec<ChallengeTarget>> {
        let candidates = self
            .challenge_candidates(bucket_id, max_reputation, usize::MAX)
            .await?;

        let mut targets: Vec<ChallengeTarget> = candidates
            .iter()
            .map(|candidate| ChallengeTarget {
                provider: convert::account_hex(&convert::to_subxt_account(&candidate.provider)),
                bucket_id,
                stake: candidate.stake,
                failure_probability: failure_probability(
                    candidate.challenges_defended.into(),
                    candidate.challenges_failed.into(),
                ),
            })
            .collect();

        targets.sort_by(|a, b| {
            b.failure_probability
                .total_cmp(&a.failure_probability)
                .then(b.stake.cmp(&a.stake))
        });
        targets.truncate(limit);

        Ok(targets)
    }

    // ═════════════════════════════════════════════════════════════════════════
    // Internal Helpers
    // ═════════════════════════════════════════════════════════════════════════

    /// Extract ChallengeId from ChallengeCreated event in finalized transaction events.
    fn extract_challenge_id(events: &ExtrinsicEvents<PolkadotConfig>) -> ClientResult<ChallengeId> {
        let created = events
            .find_first::<ChallengeCreated>()
            .ok_or_else(|| {
                ClientError::Chain(
                    "ChallengeCreated event not found in transaction events".to_string(),
                )
            })?
            .map_err(|e| {
                ClientError::Chain(format!("Failed to decode ChallengeCreated event: {e}"))
            })?;

        Ok(ChallengeId {
            deadline: created.challenge_id.deadline,
            index: created.challenge_id.index,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Types
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
pub struct ChallengeId {
    pub deadline: u32,
    pub index: u16,
}

#[derive(Debug, Clone)]
pub struct ChallengeInfo {
    pub challenge_id: ChallengeId,
    pub bucket_id: BucketId,
    pub provider: String,
    pub deadline: u32,
    pub deposit: u128,
    pub status: ChallengeStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChallengeStatus {
    Pending,
    Responded { response_time: u32 },
    Expired,
}

#[derive(Debug, Clone)]
pub struct ProviderAnalysis {
    pub provider: String,
    pub reputation: u8,
    pub last_checkpoint_age: u32,
    pub challenge_success_rate: f64,
    pub recommendation: ChallengeRecommendation,
}

#[derive(Debug, Clone)]
pub enum ChallengeRecommendation {
    /// Highly recommended to challenge
    Challenge,
    /// Monitor but don't challenge yet
    Monitor,
    /// Don't challenge (provider is reliable)
    Skip,
}

#[derive(Debug, Clone)]
pub struct ChallengeTarget {
    pub provider: String,
    pub bucket_id: BucketId,
    pub stake: u128,
    pub failure_probability: f64,
}

/// `Expired` once the anchor clock has passed the deadline; the provider may
/// still respond while `anchor <= deadline`.
fn challenge_status(deadline: u32, anchor: u32) -> ChallengeStatus {
    if anchor > deadline {
        ChallengeStatus::Expired
    } else {
        ChallengeStatus::Pending
    }
}

/// Estimated probability that the provider fails a challenge: its historic
/// failure rate, shrunk toward a 10% prior so untested providers are not
/// ranked at zero.
fn failure_probability(defended: u64, failed: u64) -> f64 {
    let total = defended.saturating_add(failed);
    let fail_rate = if total == 0 {
        0.1
    } else {
        failed as f64 / total as f64
    };
    (fail_rate * 0.8 + 0.1).min(1.0)
}

/// The challenge extrinsic that applies to a provider's role in a bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChallengeCall {
    Checkpoint,
    Replica,
}

impl ChallengeCall {
    fn for_role(role: &ProviderRole<u128, u32>) -> Self {
        match role {
            ProviderRole::Primary => Self::Checkpoint,
            ProviderRole::Replica { .. } => Self::Replica,
        }
    }
}

/// A provider to challenge, the challenge call for its role, and its
/// challenge record.
#[derive(Debug, Clone)]
struct ChallengeCandidate {
    provider: AccountId32,
    call: ChallengeCall,
    stake: u128,
    challenges_defended: u32,
    challenges_failed: u32,
}

/// Keep the providers with reputation below `max_reputation`, worst first.
fn low_reputation_first<K>(
    providers: Vec<(K, ProviderInfoResponse)>,
    max_reputation: u8,
) -> Vec<(K, ProviderInfoResponse)> {
    let mut low: Vec<_> = providers
        .into_iter()
        .filter(|(_, info)| info.stats.reputation < max_reputation)
        .collect();
    low.sort_by_key(|(_, info)| info.stats.reputation);
    low
}

#[cfg(test)]
mod tests {
    use super::*;
    use storage_subxt::api::runtime_types::pallet_storage_provider::runtime_api::ProviderStatsInfo;
    use subxt::utils::AccountId32 as SubxtAccountId32;

    #[test]
    fn challenge_is_pending_until_the_anchor_passes_the_deadline() {
        assert_eq!(challenge_status(101, 100), ChallengeStatus::Pending);
        assert_eq!(challenge_status(101, 101), ChallengeStatus::Pending);
        assert_eq!(challenge_status(101, 102), ChallengeStatus::Expired);
    }

    fn provider(byte: u8, reputation: u8) -> (SubxtAccountId32, ProviderInfoResponse) {
        (
            SubxtAccountId32([byte; 32]),
            ProviderInfoResponse {
                multiaddr: vec![],
                public_key: vec![],
                stake: byte.into(),
                committed_bytes: 0,
                min_duration: 0,
                max_duration: 0,
                price_per_byte: 0,
                accepting_primary: true,
                replica_sync_price: None,
                accepting_extensions: true,
                max_capacity: 0,
                min_agreement_bytes: 0,
                available_capacity: None,
                stats: ProviderStatsInfo {
                    registered_at: 0,
                    agreements_total: 0,
                    agreements_extended: 0,
                    agreements_not_extended: 0,
                    agreements_burned: 0,
                    amount_burned: 0,
                    total_bytes_committed: 0,
                    challenges_received_authorized: 0,
                    challenges_received_public: 0,
                    challenges_failed: 0,
                    lifetime_revenue: 0,
                    reputation,
                },
            },
        )
    }

    fn accounts(providers: &[(SubxtAccountId32, ProviderInfoResponse)]) -> Vec<u8> {
        providers.iter().map(|(account, _)| account.0[0]).collect()
    }

    #[test]
    fn low_reputation_first_keeps_providers_strictly_below_the_threshold() {
        let providers = vec![
            provider(1, 60),
            provider(2, 59),
            provider(3, 100),
            provider(4, 0),
        ];

        assert_eq!(accounts(&low_reputation_first(providers, 60)), vec![4, 2]);
    }

    #[test]
    fn low_reputation_first_sorts_worst_first_and_keeps_chain_order_on_ties() {
        let providers = vec![
            provider(1, 50),
            provider(2, 10),
            provider(3, 50),
            provider(4, 30),
        ];

        assert_eq!(
            accounts(&low_reputation_first(providers, 100)),
            vec![2, 4, 1, 3]
        );
    }

    #[test]
    fn low_reputation_first_with_zero_threshold_returns_nothing() {
        let providers = vec![provider(1, 0), provider(2, 100)];

        assert!(low_reputation_first(providers, 0).is_empty());
    }

    #[test]
    fn primaries_get_a_checkpoint_challenge_and_replicas_a_replica_challenge() {
        assert_eq!(
            ChallengeCall::for_role(&ProviderRole::Primary),
            ChallengeCall::Checkpoint
        );
        assert_eq!(
            ChallengeCall::for_role(&ProviderRole::Replica {
                sync_balance: 0,
                sync_price: 0,
                min_sync_interval: 0,
                last_sync: None,
            }),
            ChallengeCall::Replica
        );
    }

    #[test]
    fn untested_providers_get_the_prior_and_failures_rank_higher() {
        assert!((failure_probability(0, 0) - 0.18).abs() < 1e-9);
        assert!(failure_probability(9, 1) < failure_probability(1, 1));
        assert!(failure_probability(0, 5) <= 1.0);
    }
}
