// SPDX-License-Identifier: Apache-2.0

//! Discovery Client - For finding and matching storage providers.
//!
//! This client provides operations for:
//! - Finding providers that match storage requirements
//! - Querying provider capacity and availability
//! - Getting recommendations for provider selection

use crate::base::{BaseClient, ClientConfig, ClientError, ClientResult};
use crate::convert;
use crate::substrate::SubstrateClient;
use sp_core::crypto::Ss58Codec;
use std::cmp::Ordering;
use storage_subxt::api;
use storage_subxt::api::runtime_types::pallet_storage_provider::runtime_api as rt_api;

/// Providers requested per `providers` runtime API call when listing every
/// provider. Equal to the runtime's page maximum; a larger limit is clamped.
const PROVIDERS_PAGE: u32 = 256;

/// Storage requirements for provider matching.
#[derive(Debug, Clone)]
pub struct StorageRequirements {
    /// Bytes needed for storage.
    pub bytes_needed: u64,
    /// Minimum agreement duration in blocks.
    pub min_duration: u32,
    /// Maximum acceptable price per byte.
    pub max_price_per_byte: u128,
    /// If true, only match providers accepting primary agreements.
    pub primary_only: bool,
}

impl Default for StorageRequirements {
    fn default() -> Self {
        Self {
            bytes_needed: 0,
            min_duration: 0,
            max_price_per_byte: u128::MAX,
            primary_only: true,
        }
    }
}

/// A storage requirement that a provider fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IneligibleReason {
    /// Provider does not accept the requested agreement kind.
    NotAccepting,
    /// Committed plus requested bytes exceed the provider's `max_capacity`.
    InsufficientCapacity,
    /// Provider's stake does not cover `MinStakePerByte` times its committed
    /// plus requested bytes.
    InsufficientStake,
    /// Requested bytes are below the provider's `min_agreement_bytes`.
    BelowMinAgreementBytes,
    /// Provider's price exceeds `max_price_per_byte`.
    PriceTooHigh,
    /// Requested duration is outside the provider's duration range.
    DurationMismatch,
}

/// A provider checked against storage requirements.
#[derive(Debug, Clone)]
pub struct MatchedProvider {
    /// Provider account ID (SS58 encoded).
    pub account: String,
    /// Provider information.
    pub info: ProviderInfo,
    /// Available capacity in bytes (None if unlimited).
    pub available_capacity: Option<u64>,
    /// Every requirement the provider fails; empty means eligible.
    pub ineligible_reasons: Vec<IneligibleReason>,
}

impl MatchedProvider {
    /// True when the provider meets every requirement.
    pub fn is_eligible(&self) -> bool {
        self.ineligible_reasons.is_empty()
    }
}

/// Provider information for discovery.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProviderInfo {
    /// Network address for connecting.
    pub multiaddr: String,
    /// Raw registered public key bytes; the scheme of the provider's
    /// signatures is whatever this key belongs to.
    pub public_key: Vec<u8>,
    /// Total stake locked.
    pub stake: u128,
    /// Currently committed bytes.
    pub committed_bytes: u64,
    /// Maximum capacity (0 = unlimited).
    pub max_capacity: u64,
    /// Smallest agreement size, in bytes, that the provider accepts
    /// (0 = no minimum).
    pub min_agreement_bytes: u64,
    /// Free capacity per the chain; `None` is unlimited, not `Some(0)` ("full").
    pub available_capacity: Option<u64>,
    /// Minimum agreement duration.
    pub min_duration: u32,
    /// Maximum agreement duration.
    pub max_duration: u32,
    /// Price per byte per block.
    pub price_per_byte: u128,
    /// Whether accepting primary agreements.
    pub accepting_primary: bool,
    /// Replica sync price (None if not accepting replicas).
    pub replica_sync_price: Option<u128>,
    /// Whether accepting extensions.
    pub accepting_extensions: bool,
    /// Total agreements ever.
    pub agreements_total: u32,
    /// Agreements extended at least once.
    pub agreements_extended: u32,
    /// Defended challenges from authorized (member/owner) challengers.
    pub challenges_received_authorized: u32,
    /// Same, for general-public challengers.
    pub challenges_received_public: u32,
    /// Failed challenges count.
    pub challenges_failed: u32,
    /// Total payment ever received for storage service. Never resets, not
    /// even on a slash.
    pub lifetime_revenue: u128,
    /// Reputation 0-100, computed on-chain by `ProviderStats::reputation`.
    pub reputation: u8,
}

impl From<rt_api::ProviderInfoResponse> for ProviderInfo {
    fn from(p: rt_api::ProviderInfoResponse) -> Self {
        Self {
            multiaddr: String::from_utf8_lossy(&p.multiaddr).into_owned(),
            public_key: p.public_key,
            stake: p.stake,
            committed_bytes: p.committed_bytes,
            max_capacity: p.max_capacity,
            min_agreement_bytes: p.min_agreement_bytes,
            available_capacity: p.available_capacity,
            min_duration: p.min_duration,
            max_duration: p.max_duration,
            price_per_byte: p.price_per_byte,
            accepting_primary: p.accepting_primary,
            replica_sync_price: p.replica_sync_price,
            accepting_extensions: p.accepting_extensions,
            agreements_total: p.stats.agreements_total,
            agreements_extended: p.stats.agreements_extended,
            challenges_received_authorized: p.stats.challenges_received_authorized,
            challenges_received_public: p.stats.challenges_received_public,
            challenges_failed: p.stats.challenges_failed,
            lifetime_revenue: p.stats.lifetime_revenue,
            reputation: p.stats.reputation,
        }
    }
}

fn accepts_agreement(info: &ProviderInfo, primary_only: bool) -> bool {
    info.accepting_primary || (!primary_only && info.replica_sync_price.is_some())
}

/// True when the provider can commit `additional_bytes` more: the new total
/// does not overflow, fits a non-zero `max_capacity`, and the provider's stake
/// covers `min_stake_per_byte` times the new total.
pub fn can_commit_bytes(
    info: &ProviderInfo,
    additional_bytes: u64,
    min_stake_per_byte: u128,
) -> bool {
    let Some(new_committed) = info.committed_bytes.checked_add(additional_bytes) else {
        return false;
    };
    fits_capacity(info, new_committed) && covers_stake(info, new_committed, min_stake_per_byte)
}

fn fits_capacity(info: &ProviderInfo, new_committed: u64) -> bool {
    info.max_capacity == 0 || new_committed <= info.max_capacity
}

fn covers_stake(info: &ProviderInfo, new_committed: u64, min_stake_per_byte: u128) -> bool {
    min_stake_per_byte
        .checked_mul(u128::from(new_committed))
        .is_some_and(|required| info.stake >= required)
}

/// Every requirement in `requirements` that the provider fails, in a fixed order.
pub fn ineligible_reasons(
    info: &ProviderInfo,
    requirements: &StorageRequirements,
    min_stake_per_byte: u128,
) -> Vec<IneligibleReason> {
    let mut reasons = Vec::new();
    if !accepts_agreement(info, requirements.primary_only) {
        reasons.push(IneligibleReason::NotAccepting);
    }

    match info.committed_bytes.checked_add(requirements.bytes_needed) {
        Some(new_committed) => {
            if !fits_capacity(info, new_committed) {
                reasons.push(IneligibleReason::InsufficientCapacity);
            }
            if !covers_stake(info, new_committed, min_stake_per_byte) {
                reasons.push(IneligibleReason::InsufficientStake);
            }
        }
        None => {
            reasons.push(IneligibleReason::InsufficientCapacity);
            reasons.push(IneligibleReason::InsufficientStake);
        }
    }

    if requirements.bytes_needed < info.min_agreement_bytes {
        reasons.push(IneligibleReason::BelowMinAgreementBytes);
    }
    if info.price_per_byte > requirements.max_price_per_byte {
        reasons.push(IneligibleReason::PriceTooHigh);
    }
    if requirements.min_duration < info.min_duration
        || requirements.min_duration > info.max_duration
    {
        reasons.push(IneligibleReason::DurationMismatch);
    }
    reasons
}

fn by_free_capacity_desc(a: Option<u64>, b: Option<u64>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(a), Some(b)) => b.cmp(&a),
    }
}

/// Check every provider against `requirements` and sort: eligible first, then
/// price per byte ascending, then free capacity descending.
pub fn rank_providers(
    providers: Vec<(String, ProviderInfo)>,
    requirements: &StorageRequirements,
    min_stake_per_byte: u128,
) -> Vec<MatchedProvider> {
    let mut ranked: Vec<MatchedProvider> = providers
        .into_iter()
        .map(|(account, info)| MatchedProvider {
            ineligible_reasons: ineligible_reasons(&info, requirements, min_stake_per_byte),
            available_capacity: info.available_capacity,
            account,
            info,
        })
        .collect();
    ranked.sort_by(|a, b| {
        (!a.is_eligible())
            .cmp(&!b.is_eligible())
            .then(a.info.price_per_byte.cmp(&b.info.price_per_byte))
            .then_with(|| by_free_capacity_desc(a.available_capacity, b.available_capacity))
    });
    ranked
}

fn best_provider(
    providers: Vec<(String, ProviderInfo)>,
    requirements: &StorageRequirements,
    min_stake_per_byte: u128,
) -> Option<MatchedProvider> {
    rank_providers(providers, requirements, min_stake_per_byte)
        .into_iter()
        .find(MatchedProvider::is_eligible)
}

fn filter_with_capacity(
    providers: Vec<(String, ProviderInfo)>,
    bytes_needed: u64,
    min_stake_per_byte: u128,
) -> impl Iterator<Item = (String, ProviderInfo)> {
    providers.into_iter().filter(move |(_, info)| {
        accepts_agreement(info, false)
            && bytes_needed >= info.min_agreement_bytes
            && can_commit_bytes(info, bytes_needed, min_stake_per_byte)
    })
}

fn recommendation_reason(
    provider: &MatchedProvider,
    estimated_cost: u128,
    budget: u128,
) -> &'static str {
    if provider.is_eligible() && provider.info.reputation >= 90 {
        "Excellent match with high reliability"
    } else if provider.is_eligible() {
        "Good match for your requirements"
    } else if estimated_cost < budget / 2 {
        "Budget-friendly option"
    } else {
        "Partial match - consider alternatives"
    }
}

/// Provider recommendation with additional context.
#[derive(Debug, Clone)]
pub struct ProviderRecommendation {
    /// The matched provider.
    pub provider: MatchedProvider,
    /// Estimated cost for the storage requirements.
    pub estimated_cost: u128,
    /// Reliability score based on challenge history (0-100).
    pub reliability_score: u8,
    /// Recommendation reason.
    pub reason: String,
}

/// Client for provider discovery and matching.
pub struct DiscoveryClient {
    base: BaseClient,
}

impl DiscoveryClient {
    /// Create a new discovery client.
    pub fn new(config: ClientConfig) -> ClientResult<Self> {
        Ok(Self {
            base: BaseClient::new(config)?,
        })
    }

    /// Create with default configuration.
    pub fn with_defaults() -> ClientResult<Self> {
        Self::new(ClientConfig::default())
    }

    /// Connect to the blockchain. Must be called before any on-chain operations.
    pub async fn connect(&mut self) -> ClientResult<()> {
        self.base.connect_chain().await
    }

    // ═════════════════════════════════════════════════════════════════════════
    // Provider Discovery
    // ═════════════════════════════════════════════════════════════════════════

    /// Find providers checked against the given storage requirements.
    ///
    /// Reads every registered provider and the `MinStakePerByte` constant,
    /// then returns the first `limit` of [`rank_providers`]: eligible
    /// providers first, then price ascending, then free capacity descending.
    ///
    /// # Results are ranked, not filtered
    ///
    /// A provider that fails a requirement is still returned, after every
    /// eligible provider, with each failed requirement in
    /// [`MatchedProvider::ineligible_reasons`].
    ///
    /// # Parameters
    /// - `requirements`: Storage requirements to match against
    /// - `limit`: Maximum number of providers to return
    ///
    /// # Example
    /// ```no_run
    /// # use storage_client::discovery::{DiscoveryClient, StorageRequirements};
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let mut client = DiscoveryClient::with_defaults()?;
    /// client.connect().await?;
    ///
    /// let requirements = StorageRequirements {
    ///     bytes_needed: 10 * 1024 * 1024 * 1024, // 10 GB
    ///     min_duration: 100_000,
    ///     max_price_per_byte: 1_000_000,
    ///     primary_only: true,
    /// };
    ///
    /// let providers = client.find_providers(requirements, 10).await?;
    /// for provider in providers {
    ///     println!("Provider {}: fails {:?}", provider.account, provider.ineligible_reasons);
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub async fn find_providers(
        &self,
        requirements: StorageRequirements,
        limit: u32,
    ) -> ClientResult<Vec<MatchedProvider>> {
        tracing::info!(
            "Finding providers: {} bytes, {} duration, max price {}",
            requirements.bytes_needed,
            requirements.min_duration,
            requirements.max_price_per_byte
        );

        let providers = self.all_providers().await?;
        let min_stake_per_byte = self.min_stake_per_byte().await?;
        let mut ranked = rank_providers(providers, &requirements, min_stake_per_byte);
        ranked.truncate(limit as usize);
        Ok(ranked)
    }

    /// Find the best provider for the given requirements.
    ///
    /// Returns the first eligible provider of the ranking, or None if no
    /// provider meets every requirement. A provider that fails a requirement
    /// would be rejected when negotiating, so it is never returned.
    pub async fn find_best_provider(
        &self,
        requirements: StorageRequirements,
    ) -> ClientResult<Option<MatchedProvider>> {
        let providers = self.all_providers().await?;
        let min_stake_per_byte = self.min_stake_per_byte().await?;
        Ok(best_provider(providers, &requirements, min_stake_per_byte))
    }

    /// Get providers with sufficient capacity for the given bytes (paginated).
    ///
    /// Only returns providers that are accepting agreements, allow
    /// `bytes_needed` as an agreement size, have enough available capacity,
    /// and hold stake sufficient to back the extra bytes. `offset` and `limit`
    /// page over the matching providers.
    ///
    /// # Parameters
    /// - `bytes_needed`: Storage capacity needed
    /// - `offset`: Pagination offset
    /// - `limit`: Maximum number of providers to return
    pub async fn providers_with_capacity(
        &self,
        bytes_needed: u64,
        offset: u32,
        limit: u32,
    ) -> ClientResult<Vec<(String, ProviderInfo)>> {
        tracing::info!(
            "Finding providers with {} bytes capacity (offset={}, limit={})",
            bytes_needed,
            offset,
            limit
        );

        let providers = self.all_providers().await?;
        let min_stake_per_byte = self.min_stake_per_byte().await?;
        Ok(
            filter_with_capacity(providers, bytes_needed, min_stake_per_byte)
                .skip(offset as usize)
                .take(limit as usize)
                .collect(),
        )
    }

    /// Get recommendations for provider selection based on requirements and budget.
    ///
    /// This method provides intelligent recommendations that consider:
    /// - Price vs. quality tradeoffs
    /// - Provider reliability (challenge history)
    /// - Geographic distribution (if multiaddr parsing is available)
    ///
    /// # Parameters
    /// - `bytes`: Storage capacity needed
    /// - `duration`: Agreement duration in blocks
    /// - `budget`: Maximum total payment
    pub async fn suggest_providers(
        &self,
        bytes: u64,
        duration: u32,
        budget: u128,
    ) -> ClientResult<Vec<ProviderRecommendation>> {
        // Calculate max price per byte from budget
        let max_price_per_byte = if bytes > 0 && duration > 0 {
            budget / (bytes as u128 * duration as u128)
        } else {
            u128::MAX
        };

        let requirements = StorageRequirements {
            bytes_needed: bytes,
            min_duration: duration,
            max_price_per_byte,
            primary_only: true,
        };

        let providers = self.find_providers(requirements, 10).await?;

        // Score and rank providers
        let recommendations: Vec<ProviderRecommendation> = providers
            .into_iter()
            .filter_map(|provider| {
                // Calculate estimated cost
                let estimated_cost = provider
                    .info
                    .price_per_byte
                    .saturating_mul(bytes as u128)
                    .saturating_mul(duration as u128);

                // filter out providers whose price above user's budget
                if estimated_cost > budget {
                    return None;
                }

                // Reputation is defined once, on-chain, by
                // `ProviderStats::reputation` - never recomputed here.
                let reliability_score = provider.info.reputation;

                let reason = recommendation_reason(&provider, estimated_cost, budget).to_string();

                Some(ProviderRecommendation {
                    provider,
                    estimated_cost,
                    reliability_score,
                    reason,
                })
            })
            .collect();

        Ok(recommendations)
    }

    // ═════════════════════════════════════════════════════════════════════════
    // Provider Information
    // ═════════════════════════════════════════════════════════════════════════

    /// Get detailed information about a specific provider.
    pub async fn get_provider_info(&self, account: &str) -> ClientResult<Option<ProviderInfo>> {
        let chain = self.base.chain()?;

        tracing::info!("Getting provider info for {}", account);

        let account_id = SubstrateClient::parse_account(account)?;

        let at = chain.at_current_block().await?;
        let info = at
            .runtime_apis()
            .call(
                api::runtime_apis()
                    .storage_provider_api()
                    .provider_info(convert::to_subxt_account(&account_id)),
            )
            .await
            .map_err(|e| ClientError::Chain(format!("provider_info runtime API failed: {e}")))?;

        Ok(info.map(ProviderInfo::from))
    }

    /// Check if a provider can commit additional bytes.
    ///
    /// Returns true if the provider is registered, has sufficient available
    /// capacity, and holds stake covering the extra bytes. It does not check
    /// whether the provider accepts new agreements.
    pub async fn can_provider_accept(
        &self,
        account: &str,
        additional_bytes: u64,
    ) -> ClientResult<bool> {
        tracing::info!(
            "Checking if provider {} can accept {} bytes",
            account,
            additional_bytes
        );

        let Some(info) = self.get_provider_info(account).await? else {
            return Ok(false);
        };
        let min_stake_per_byte = self.min_stake_per_byte().await?;
        Ok(can_commit_bytes(
            &info,
            additional_bytes,
            min_stake_per_byte,
        ))
    }

    /// List one page of registered providers, in the runtime's key order.
    ///
    /// The page starts after the provider `start_after` (an SS58 address), or
    /// at the first provider when it is `None`. The runtime clamps `limit` to
    /// 256. A page with `limit` entries may have a next page: pass its last
    /// account as `start_after`.
    pub async fn list_providers(
        &self,
        start_after: Option<&str>,
        limit: u32,
    ) -> ClientResult<Vec<(String, ProviderInfo)>> {
        tracing::info!(
            "Listing providers (start_after={:?}, limit={})",
            start_after,
            limit
        );

        let start_after = start_after
            .map(|account| {
                SubstrateClient::parse_account(account)
                    .map(|account_id| convert::to_subxt_account(&account_id))
            })
            .transpose()?;

        let chain = self.base.chain()?;
        let at = chain.at_current_block().await?;

        let page = at
            .runtime_apis()
            .call(
                api::runtime_apis()
                    .storage_provider_api()
                    .providers(start_after, limit),
            )
            .await
            .map_err(|e| ClientError::Chain(format!("providers runtime API failed: {e}")))?;

        Ok(page
            .into_iter()
            .map(|(account, info)| {
                (
                    convert::to_sp_account(&account).to_ss58check(),
                    ProviderInfo::from(info),
                )
            })
            .collect())
    }

    /// Every registered provider, read page by page with a cursor, so a
    /// registration or removal between two pages cannot skip or repeat one.
    async fn all_providers(&self) -> ClientResult<Vec<(String, ProviderInfo)>> {
        let mut providers: Vec<(String, ProviderInfo)> = Vec::new();
        loop {
            let start_after = providers.last().map(|(account, _)| account.as_str());
            let page = self.list_providers(start_after, PROVIDERS_PAGE).await?;
            let full = page.len() == PROVIDERS_PAGE as usize;
            providers.extend(page);
            if !full {
                return Ok(providers);
            }
        }
    }

    async fn min_stake_per_byte(&self) -> ClientResult<u128> {
        self.base
            .chain()?
            .at_current_block()
            .await?
            .constants()
            .entry(
                api::constants()
                    .storage_provider()
                    .min_stake_per_byte()
                    .unvalidated(),
            )
            .map_err(|e| ClientError::Chain(format!("Failed to decode MinStakePerByte: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN_STAKE: u128 = 10;

    fn info() -> ProviderInfo {
        ProviderInfo {
            multiaddr: "/ip4/127.0.0.1/tcp/3333".into(),
            public_key: vec![],
            stake: 1_000_000,
            committed_bytes: 0,
            max_capacity: 0,
            min_agreement_bytes: 0,
            available_capacity: None,
            min_duration: 10,
            max_duration: 1000,
            price_per_byte: 1,
            accepting_primary: true,
            replica_sync_price: None,
            accepting_extensions: true,
            agreements_total: 0,
            agreements_extended: 0,
            challenges_received_authorized: 0,
            challenges_received_public: 0,
            challenges_failed: 0,
            lifetime_revenue: 0,
            reputation: 100,
        }
    }

    fn requirements() -> StorageRequirements {
        StorageRequirements {
            bytes_needed: 100,
            min_duration: 100,
            max_price_per_byte: 10,
            primary_only: true,
        }
    }

    fn reasons(info: &ProviderInfo) -> Vec<IneligibleReason> {
        ineligible_reasons(info, &requirements(), MIN_STAKE)
    }

    #[test]
    fn eligible_provider_has_no_reasons() {
        assert!(reasons(&info()).is_empty());
    }

    #[test]
    fn primary_only_request_rejects_provider_without_primaries() {
        let p = ProviderInfo {
            accepting_primary: false,
            replica_sync_price: Some(1),
            ..info()
        };
        assert_eq!(reasons(&p), vec![IneligibleReason::NotAccepting]);
    }

    #[test]
    fn replica_request_accepts_replica_only_provider() {
        let p = ProviderInfo {
            accepting_primary: false,
            replica_sync_price: Some(1),
            ..info()
        };
        let req = StorageRequirements {
            primary_only: false,
            ..requirements()
        };
        assert!(ineligible_reasons(&p, &req, MIN_STAKE).is_empty());
    }

    #[test]
    fn replica_request_rejects_provider_accepting_neither() {
        let p = ProviderInfo {
            accepting_primary: false,
            ..info()
        };
        let req = StorageRequirements {
            primary_only: false,
            ..requirements()
        };
        assert_eq!(
            ineligible_reasons(&p, &req, MIN_STAKE),
            vec![IneligibleReason::NotAccepting]
        );
    }

    #[test]
    fn committed_plus_needed_above_max_capacity_is_insufficient_capacity() {
        let p = ProviderInfo {
            committed_bytes: 50,
            max_capacity: 149,
            ..info()
        };
        assert_eq!(reasons(&p), vec![IneligibleReason::InsufficientCapacity]);
    }

    #[test]
    fn request_filling_capacity_exactly_is_eligible() {
        let p = ProviderInfo {
            committed_bytes: 50,
            max_capacity: 150,
            ..info()
        };
        assert!(reasons(&p).is_empty());
    }

    #[test]
    fn stake_below_committed_plus_needed_is_insufficient_stake() {
        let p = ProviderInfo {
            committed_bytes: 50,
            stake: 150 * MIN_STAKE - 1,
            ..info()
        };
        assert_eq!(reasons(&p), vec![IneligibleReason::InsufficientStake]);
        let p = ProviderInfo {
            committed_bytes: 50,
            stake: 150 * MIN_STAKE,
            ..info()
        };
        assert!(reasons(&p).is_empty());
    }

    #[test]
    fn committed_plus_needed_overflowing_u64_fails_capacity_and_stake() {
        let p = ProviderInfo {
            committed_bytes: u64::MAX,
            stake: u128::MAX,
            ..info()
        };
        assert_eq!(
            reasons(&p),
            vec![
                IneligibleReason::InsufficientCapacity,
                IneligibleReason::InsufficientStake
            ]
        );
    }

    #[test]
    fn required_stake_overflowing_u128_is_insufficient_stake() {
        let p = ProviderInfo {
            stake: u128::MAX,
            ..info()
        };
        assert_eq!(
            ineligible_reasons(&p, &requirements(), u128::MAX),
            vec![IneligibleReason::InsufficientStake]
        );
    }

    #[test]
    fn request_below_min_agreement_bytes_is_rejected() {
        let p = ProviderInfo {
            min_agreement_bytes: 101,
            ..info()
        };
        assert_eq!(reasons(&p), vec![IneligibleReason::BelowMinAgreementBytes]);
    }

    #[test]
    fn price_above_max_is_too_high() {
        let p = ProviderInfo {
            price_per_byte: 11,
            ..info()
        };
        assert_eq!(reasons(&p), vec![IneligibleReason::PriceTooHigh]);
    }

    #[test]
    fn duration_outside_provider_range_is_mismatch() {
        let p = ProviderInfo {
            min_duration: 101,
            ..info()
        };
        assert_eq!(reasons(&p), vec![IneligibleReason::DurationMismatch]);
        let p = ProviderInfo {
            max_duration: 99,
            ..info()
        };
        assert_eq!(reasons(&p), vec![IneligibleReason::DurationMismatch]);
    }

    #[test]
    fn every_failing_requirement_is_reported() {
        let p = ProviderInfo {
            accepting_primary: false,
            max_capacity: 1,
            stake: 0,
            min_agreement_bytes: 1000,
            price_per_byte: 100,
            min_duration: 1000,
            ..info()
        };
        assert_eq!(
            reasons(&p),
            vec![
                IneligibleReason::NotAccepting,
                IneligibleReason::InsufficientCapacity,
                IneligibleReason::InsufficientStake,
                IneligibleReason::BelowMinAgreementBytes,
                IneligibleReason::PriceTooHigh,
                IneligibleReason::DurationMismatch,
            ]
        );
    }

    #[test]
    fn can_commit_bytes_checks_capacity_stake_and_overflow() {
        let p = ProviderInfo {
            committed_bytes: 50,
            max_capacity: 150,
            stake: 1500,
            ..info()
        };
        assert!(can_commit_bytes(&p, 100, MIN_STAKE));
        assert!(can_commit_bytes(&p, 0, MIN_STAKE));
        assert!(!can_commit_bytes(&p, 101, MIN_STAKE));
        assert!(!can_commit_bytes(
            &ProviderInfo {
                stake: 1499,
                ..p.clone()
            },
            100,
            MIN_STAKE
        ));
        assert!(!can_commit_bytes(&p, 100, u128::MAX));
        assert!(!can_commit_bytes(
            &ProviderInfo {
                committed_bytes: u64::MAX,
                ..info()
            },
            1,
            0
        ));
    }

    #[test]
    fn can_commit_bytes_rejects_zero_bytes_above_capacity() {
        let p = ProviderInfo {
            committed_bytes: 200,
            max_capacity: 150,
            ..info()
        };
        assert!(!can_commit_bytes(&p, 0, 0));
    }

    #[test]
    fn can_commit_bytes_ignores_acceptance() {
        let p = ProviderInfo {
            accepting_primary: false,
            ..info()
        };
        assert!(can_commit_bytes(&p, 100, MIN_STAKE));
    }

    fn accounts(ranked: &[MatchedProvider]) -> Vec<&str> {
        ranked.iter().map(|m| m.account.as_str()).collect()
    }

    #[test]
    fn rank_orders_eligible_first_then_price_then_free_capacity() {
        let metered = |available| ProviderInfo {
            max_capacity: 1_000,
            available_capacity: Some(available),
            ..info()
        };
        let providers = vec![
            (
                "too-expensive".into(),
                ProviderInfo {
                    price_per_byte: 11,
                    ..info()
                },
            ),
            (
                "price-2".into(),
                ProviderInfo {
                    price_per_byte: 2,
                    ..info()
                },
            ),
            ("price-1-small".into(), metered(200)),
            ("price-1-unlimited".into(), info()),
            ("price-1-large".into(), metered(800)),
        ];
        let ranked = rank_providers(providers, &requirements(), MIN_STAKE);
        assert_eq!(
            accounts(&ranked),
            vec![
                "price-1-unlimited",
                "price-1-large",
                "price-1-small",
                "price-2",
                "too-expensive"
            ]
        );
        assert_eq!(
            ranked[4].ineligible_reasons,
            vec![IneligibleReason::PriceTooHigh]
        );
        assert!(ranked[..4].iter().all(MatchedProvider::is_eligible));
    }

    #[test]
    fn rank_orders_ineligible_providers_by_price() {
        let providers = vec![
            (
                "b".into(),
                ProviderInfo {
                    accepting_primary: false,
                    price_per_byte: 5,
                    ..info()
                },
            ),
            (
                "a".into(),
                ProviderInfo {
                    accepting_primary: false,
                    price_per_byte: 3,
                    ..info()
                },
            ),
        ];
        let ranked = rank_providers(providers, &requirements(), MIN_STAKE);
        assert_eq!(accounts(&ranked), vec!["a", "b"]);
    }

    #[test]
    fn best_provider_skips_cheaper_ineligible_provider() {
        let providers = vec![
            (
                "cheap-no-stake".into(),
                ProviderInfo {
                    price_per_byte: 1,
                    stake: 0,
                    ..info()
                },
            ),
            (
                "eligible".into(),
                ProviderInfo {
                    price_per_byte: 5,
                    ..info()
                },
            ),
        ];
        let best = best_provider(providers, &requirements(), MIN_STAKE).expect("eligible provider");
        assert_eq!(best.account, "eligible");
    }

    #[test]
    fn best_provider_is_none_without_eligible_provider() {
        let providers = vec![("no-stake".into(), ProviderInfo { stake: 0, ..info() })];
        assert!(best_provider(providers, &requirements(), MIN_STAKE).is_none());
    }

    #[test]
    fn filter_with_capacity_keeps_accepting_providers_that_can_commit() {
        let providers = vec![
            ("ok".into(), info()),
            (
                "replica".into(),
                ProviderInfo {
                    accepting_primary: false,
                    replica_sync_price: Some(1),
                    ..info()
                },
            ),
            (
                "closed".into(),
                ProviderInfo {
                    accepting_primary: false,
                    ..info()
                },
            ),
            (
                "min-size".into(),
                ProviderInfo {
                    min_agreement_bytes: 101,
                    ..info()
                },
            ),
            (
                "full".into(),
                ProviderInfo {
                    max_capacity: 99,
                    ..info()
                },
            ),
            ("no-stake".into(), ProviderInfo { stake: 0, ..info() }),
        ];
        let kept: Vec<String> = filter_with_capacity(providers, 100, MIN_STAKE)
            .map(|(a, _)| a)
            .collect();
        assert_eq!(kept, vec!["ok", "replica"]);
    }

    #[test]
    fn recommendation_reason_uses_eligibility_and_reputation() {
        let matched = |reasons: Vec<IneligibleReason>, reputation| MatchedProvider {
            account: "p".into(),
            info: ProviderInfo {
                reputation,
                ..info()
            },
            available_capacity: None,
            ineligible_reasons: reasons,
        };
        let ineligible = vec![IneligibleReason::PriceTooHigh];
        assert_eq!(
            recommendation_reason(&matched(vec![], 90), 10, 100),
            "Excellent match with high reliability"
        );
        assert_eq!(
            recommendation_reason(&matched(vec![], 89), 10, 100),
            "Good match for your requirements"
        );
        assert_eq!(
            recommendation_reason(&matched(ineligible.clone(), 100), 49, 100),
            "Budget-friendly option"
        );
        assert_eq!(
            recommendation_reason(&matched(ineligible, 100), 50, 100),
            "Partial match - consider alternatives"
        );
    }
}
