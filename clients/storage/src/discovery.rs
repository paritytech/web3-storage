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
use storage_subxt::api;
use storage_subxt::api::runtime_types::pallet_storage_provider::runtime_api as rt_api;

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

/// Reason for partial match when provider doesn't fully meet requirements.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PartialMatchReason {
    /// Provider's price exceeds max_price_per_byte.
    PriceTooHigh,
    /// Provider doesn't have enough available capacity.
    InsufficientCapacity,
    /// Provider's duration constraints don't match.
    DurationMismatch,
    /// Provider is not accepting agreements.
    NotAccepting,
    /// Requested bytes are below the provider's `min_agreement_bytes`.
    BelowMinAgreementBytes,
}

/// Provider matching result.
#[derive(Debug, Clone)]
pub struct MatchedProvider {
    /// Provider account ID (SS58 encoded).
    pub account: String,
    /// Provider information.
    pub info: ProviderInfo,
    /// Match score (0-100, 100 = perfect match).
    pub match_score: u8,
    /// Available capacity in bytes (None if unlimited).
    pub available_capacity: Option<u64>,
    /// If not a perfect match, why.
    pub partial_reason: Option<PartialMatchReason>,
}

impl MatchedProvider {
    /// True when the provider meets every requirement (score 100, no partial reason).
    fn is_full_match(&self) -> bool {
        self.match_score == 100 && self.partial_reason.is_none()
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

/// Why a provider operation did not submit a transaction, or why the chain
/// rejected the one it submitted.
#[derive(Debug, thiserror::Error)]
pub enum ProviderInfoError {
    /// The signing account is already a registered provider.
    #[error("account {account} is already registered as a provider")]
    AlreadyRegistered {
        /// The signing account.
        account: String,
    },

    /// The signing account is not a registered provider.
    #[error("account {account} is not a registered provider")]
    NotRegistered {
        /// The signing account.
        account: String,
    },

    /// The provider still has committed bytes. The pallet rejects a
    /// deregistration until every agreement has ended.
    #[error(
        "provider {account} still has {committed_bytes} committed bytes; its agreements must end before it can deregister"
    )]
    HasActiveAgreements {
        /// The signing account.
        account: String,
        /// Bytes committed across live agreements.
        committed_bytes: u64,
    },

    /// The new settings fail [`ProviderSettings::validate`].
    ///
    /// [`ProviderSettings::validate`]: crate::ProviderSettings::validate
    #[error("invalid input: {0}")]
    Settings(#[from] crate::SettingsError),

    /// A chain read or write failed, or the chain rejected the transaction.
    #[error(transparent)]
    Chain(#[from] ClientError),
}

impl ProviderInfo {
    /// The provider's settings, as [`ProviderClient::update_settings`] takes them.
    ///
    /// [`ProviderClient::update_settings`]: crate::ProviderClient::update_settings
    pub fn settings(&self) -> crate::ProviderSettings {
        crate::ProviderSettings {
            price_per_byte: self.price_per_byte,
            min_duration: self.min_duration,
            max_duration: self.max_duration,
            accepting_primary: self.accepting_primary,
            replica_sync_price: self.replica_sync_price,
            accepting_extensions: self.accepting_extensions,
            max_capacity: self.max_capacity,
            min_agreement_bytes: self.min_agreement_bytes,
        }
    }

    /// A provider can deregister only with no committed bytes.
    pub fn check_deregister(&self, account: &str) -> Result<(), ProviderInfoError> {
        if self.committed_bytes > 0 {
            return Err(ProviderInfoError::HasActiveAgreements {
                account: account.to_string(),
                committed_bytes: self.committed_bytes,
            });
        }
        Ok(())
    }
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

impl From<rt_api::PartialMatchReason> for PartialMatchReason {
    fn from(r: rt_api::PartialMatchReason) -> Self {
        match r {
            rt_api::PartialMatchReason::PriceTooHigh => Self::PriceTooHigh,
            rt_api::PartialMatchReason::InsufficientCapacity => Self::InsufficientCapacity,
            rt_api::PartialMatchReason::DurationMismatch => Self::DurationMismatch,
            rt_api::PartialMatchReason::NotAccepting => Self::NotAccepting,
            rt_api::PartialMatchReason::BelowMinAgreementBytes => Self::BelowMinAgreementBytes,
        }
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

    /// Find providers matching the given storage requirements.
    ///
    /// Returns up to `limit` providers, sorted by match score (best first).
    /// Ties are broken by price ascending (cheaper wins).
    ///
    /// Matching and scoring happen on-chain via
    /// `StorageProviderApi::find_matching_providers`, so this is one call
    /// rather than a scan of the whole provider directory.
    ///
    /// # Results are ranked, not filtered
    ///
    /// `max_price_per_byte` is a *scoring* input, not a hard filter: a
    /// provider charging above it is still returned, with its score reduced
    /// and [`PartialMatchReason::PriceTooHigh`] set. Callers that need a
    /// budget guarantee must check `info.price_per_byte` themselves. The same
    /// is true of capacity and duration.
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
    ///     println!("Provider {}: score {}", provider.account, provider.match_score);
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

        let chain = self.base.chain()?;
        let at = chain.at_current_block().await?;

        let matched = at
            .runtime_apis()
            .call(
                api::runtime_apis()
                    .storage_provider_api()
                    .find_matching_providers(
                        rt_api::StorageRequirements {
                            bytes_needed: requirements.bytes_needed,
                            min_duration: requirements.min_duration,
                            max_price_per_byte: requirements.max_price_per_byte,
                            primary_only: requirements.primary_only,
                        },
                        limit,
                    ),
            )
            .await
            .map_err(|e| {
                ClientError::Chain(format!("find_matching_providers runtime API failed: {e}"))
            })?;

        // Already sorted by score descending, price ascending, and truncated
        // to `limit` on-chain.
        Ok(matched
            .into_iter()
            .filter_map(|m| {
                let account = convert::account_from_runtime_api(&m.account, "provider")?;
                Some(MatchedProvider {
                    account: convert::to_sp_account(&account).to_ss58check(),
                    info: ProviderInfo::from(m.info),
                    match_score: m.match_score,
                    available_capacity: m.available_capacity,
                    partial_reason: m.partial_reason.map(PartialMatchReason::from),
                })
            })
            .collect())
    }

    /// Find the best provider for the given requirements.
    ///
    /// Returns the highest-scoring provider, or None if no provider fully
    /// matches the requirements. A partial match (price, capacity, duration,
    /// minimum size or availability) would be rejected when negotiating, so it
    /// is never returned.
    pub async fn find_best_provider(
        &self,
        requirements: StorageRequirements,
    ) -> ClientResult<Option<MatchedProvider>> {
        let providers = self.find_providers(requirements, 1).await?;
        Ok(providers.into_iter().find(MatchedProvider::is_full_match))
    }

    /// Get providers with sufficient capacity for the given bytes (paginated).
    ///
    /// Only returns providers that are accepting agreements, have enough
    /// available capacity, and hold stake sufficient to back the extra bytes.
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

        let chain = self.base.chain()?;
        let at = chain.at_current_block().await?;

        let page = at
            .runtime_apis()
            .call(
                api::runtime_apis()
                    .storage_provider_api()
                    .providers_with_capacity(bytes_needed, offset, limit),
            )
            .await
            .map_err(|e| {
                ClientError::Chain(format!("providers_with_capacity runtime API failed: {e}"))
            })?;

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

                // Generate recommendation reason
                let reason = if provider.match_score == 100 && reliability_score >= 90 {
                    "Excellent match with high reliability".to_string()
                } else if provider.match_score >= 80 {
                    "Good match for your requirements".to_string()
                } else if estimated_cost < budget / 2 {
                    "Budget-friendly option".to_string()
                } else {
                    "Partial match - consider alternatives".to_string()
                };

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

    /// Check if a provider can accept additional bytes.
    ///
    /// Returns true if the provider is accepting agreements, has sufficient
    /// available capacity, and holds stake covering the extra bytes.
    pub async fn can_provider_accept(
        &self,
        account: &str,
        additional_bytes: u64,
    ) -> ClientResult<bool> {
        let chain = self.base.chain()?;

        tracing::info!(
            "Checking if provider {} can accept {} bytes",
            account,
            additional_bytes
        );

        let account_id = SubstrateClient::parse_account(account)?;

        let at = chain.at_current_block().await?;
        at.runtime_apis()
            .call(
                api::runtime_apis()
                    .storage_provider_api()
                    .can_accept_bytes(convert::to_subxt_account(&account_id), additional_bytes),
            )
            .await
            .map_err(|e| ClientError::Chain(format!("can_accept_bytes runtime API failed: {e}")))
    }

    /// List all registered providers (paginated).
    pub async fn list_providers(
        &self,
        offset: u32,
        limit: u32,
    ) -> ClientResult<Vec<(String, ProviderInfo)>> {
        tracing::info!("Listing providers (offset={}, limit={})", offset, limit);

        let chain = self.base.chain()?;
        let at = chain.at_current_block().await?;

        let page = at
            .runtime_apis()
            .call(
                api::runtime_apis()
                    .storage_provider_api()
                    .providers(offset, limit),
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(committed_bytes: u64) -> ProviderInfo {
        ProviderInfo {
            multiaddr: "/ip4/127.0.0.1/tcp/3333".to_string(),
            public_key: vec![0; 32],
            stake: 1_000,
            committed_bytes,
            max_capacity: 0,
            min_agreement_bytes: 0,
            available_capacity: None,
            min_duration: 10,
            max_duration: 100,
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

    /// The pallet rejects `deregister_provider` while the provider has
    /// committed bytes. The check reports that without a transaction, with
    /// the byte count the operator has to wait for.
    #[test]
    fn deregister_check_rejects_committed_bytes() {
        assert!(provider(0).check_deregister("5abc").is_ok());

        let err = provider(1).check_deregister("5abc").unwrap_err();
        assert!(
            matches!(
                &err,
                ProviderInfoError::HasActiveAgreements { account, committed_bytes: 1 }
                    if account == "5abc"
            ),
            "{err}"
        );
    }
}
