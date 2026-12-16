// SPDX-License-Identifier: Apache-2.0

use crate::*;
use alloc::vec::Vec;
use frame_support::pallet_prelude::*;
use sp_runtime::traits::{SaturatedConversion, Saturating};
use storage_primitives::BucketId;

fn challenge_to_response<T: Config>(
    deadline: BlockNumberFor<T>,
    index: u16,
    c: Challenge<T>,
) -> crate::runtime_api::ChallengeResponse {
    crate::runtime_api::ChallengeResponse {
        bucket_id: c.bucket_id,
        provider: c.provider.encode(),
        challenger: c.challenger.encode(),
        commitment: c.commitment,
        target: c.target,
        deadline: deadline.saturated_into(),
        index,
        deposit: c.deposit.saturated_into::<u128>(),
        authorized: c.authorized,
    }
}

fn agreement_to_response<T: Config>(
    bucket_id: BucketId,
    provider: &T::AccountId,
    agreement: StorageAgreement<T>,
) -> crate::runtime_api::AgreementResponse {
    crate::runtime_api::AgreementResponse {
        bucket_id,
        owner: agreement.owner.encode(),
        provider: provider.encode(),
        max_bytes: agreement.max_bytes,
        payment_locked: agreement.payment_locked.saturated_into::<u128>(),
        price_per_byte: agreement.price_per_byte.saturated_into::<u128>(),
        expires_at: agreement.expires_at.saturated_into::<u32>(),
        extensions_blocked: agreement.extensions_blocked,
        role: match agreement.role {
            ProviderRole::Primary => ProviderRole::Primary,
            ProviderRole::Replica {
                sync_balance,
                sync_price,
                min_sync_interval,
                last_sync,
            } => ProviderRole::Replica {
                sync_balance: sync_balance.saturated_into::<u128>(),
                sync_price: sync_price.saturated_into::<u128>(),
                min_sync_interval: min_sync_interval.saturated_into::<u32>(),
                last_sync: last_sync.map(|r| ReplicaSyncRecord {
                    commitment: r.commitment,
                    block: r.block.saturated_into::<u32>(),
                }),
            },
        },
        started_at: agreement.started_at.saturated_into::<u32>(),
    }
}

impl<T: Config> Pallet<T> {
    /// The anchor block: the clock every pallet duration (timeouts, expiries,
    /// `valid_until`) is measured against. Whether that is a relay
    /// chain block, parachain block, or something else is a
    /// [`Config::BlockNumberProvider`] detail — callers (including off-chain
    /// consumers via the `current_anchor_block` runtime API) need not care.
    /// The relay chain in production, `System` in tests.
    pub fn current_anchor_block() -> BlockNumberFor<T> {
        <T::BlockNumberProvider as sp_runtime::traits::BlockNumberProvider>::current_block_number()
    }

    /// Milliseconds per anchor block; pairs with
    /// [`Self::current_anchor_block`] so off-chain consumers can humanize
    /// anchor-denominated durations.
    pub fn anchor_block_time_millis() -> u64 {
        T::AnchorBlockTimeMillis::get()
    }

    /// Query provider information.
    pub fn query_provider_info(
        provider: &T::AccountId,
    ) -> Option<crate::runtime_api::ProviderInfoResponse> {
        Providers::<T>::get(provider).map(|info| {
            let max_capacity = info.settings.max_capacity;
            let available_capacity = if max_capacity > 0 {
                Some(max_capacity.saturating_sub(info.committed_bytes))
            } else {
                None // Unlimited
            };

            crate::runtime_api::ProviderInfoResponse {
                multiaddr: info.multiaddr.to_vec(),
                public_key: info.public_key.to_vec(),
                stake: info.stake.saturated_into::<u128>(),
                committed_bytes: info.committed_bytes,
                min_duration: info.settings.min_duration.saturated_into::<u32>(),
                max_duration: info.settings.max_duration.saturated_into::<u32>(),
                price_per_byte: info.settings.price_per_byte.saturated_into::<u128>(),
                accepting_primary: info.settings.accepting_primary,
                replica_sync_price: info
                    .settings
                    .replica_sync_price
                    .map(|p| p.saturated_into::<u128>()),
                accepting_extensions: info.settings.accepting_extensions,
                max_capacity,
                min_agreement_bytes: info.settings.min_agreement_bytes,
                available_capacity,
                stats: crate::runtime_api::ProviderStatsInfo::from(&info.stats),
            }
        })
    }

    /// Query all providers (paginated).
    pub fn query_providers(
        offset: u32,
        limit: u32,
    ) -> Vec<(T::AccountId, crate::runtime_api::ProviderInfoResponse)> {
        Providers::<T>::iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(|(account, info)| {
                let max_capacity = info.settings.max_capacity;
                let available_capacity = if max_capacity > 0 {
                    Some(max_capacity.saturating_sub(info.committed_bytes))
                } else {
                    None // Unlimited
                };

                (
                    account,
                    crate::runtime_api::ProviderInfoResponse {
                        multiaddr: info.multiaddr.to_vec(),
                        public_key: info.public_key.to_vec(),
                        stake: info.stake.saturated_into::<u128>(),
                        committed_bytes: info.committed_bytes,
                        min_duration: info.settings.min_duration.saturated_into::<u32>(),
                        max_duration: info.settings.max_duration.saturated_into::<u32>(),
                        price_per_byte: info.settings.price_per_byte.saturated_into::<u128>(),
                        accepting_primary: info.settings.accepting_primary,
                        replica_sync_price: info
                            .settings
                            .replica_sync_price
                            .map(|p| p.saturated_into::<u128>()),
                        accepting_extensions: info.settings.accepting_extensions,
                        max_capacity,
                        min_agreement_bytes: info.settings.min_agreement_bytes,
                        available_capacity,
                        stats: crate::runtime_api::ProviderStatsInfo::from(&info.stats),
                    },
                )
            })
            .collect()
    }

    /// Query bucket information.
    pub fn query_bucket_info(bucket_id: BucketId) -> Option<crate::runtime_api::BucketResponse> {
        Buckets::<T>::get(bucket_id).map(|bucket| crate::runtime_api::BucketResponse {
            bucket_id,
            member_count: bucket.member_count,
            admin_count: bucket.admin_count,
            frozen_start_seq: bucket.frozen_start_seq,
            min_providers: bucket.min_providers,
            primary_providers: bucket
                .primary_providers
                .iter()
                .map(|p| p.encode())
                .collect(),
            snapshot: bucket.snapshot.map(|s| BucketSnapshot {
                commitment: s.commitment,
                checkpoint_block: s.checkpoint_block.saturated_into::<u32>(),
                primary_signers: s.primary_signers.clone(),
            }),
            total_snapshots: bucket.total_snapshots,
            visibility: bucket.visibility,
        })
    }

    /// Query a bucket's members, at most `limit` (clamped to
    /// `MAX_BUCKET_MEMBERS_PAGE`), in `BucketMembers` key order, starting after
    /// `start_after`.
    pub fn query_bucket_members(
        bucket_id: BucketId,
        start_after: Option<T::AccountId>,
        limit: u32,
    ) -> Vec<(T::AccountId, storage_primitives::Role)> {
        let limit = limit.min(crate::runtime_api::MAX_BUCKET_MEMBERS_PAGE) as usize;
        match start_after {
            Some(account) => BucketMembers::<T>::iter_prefix_from(
                bucket_id,
                BucketMembers::<T>::hashed_key_for(bucket_id, account),
            )
            .take(limit)
            .map(|(account, member)| (account, member.role))
            .collect(),
            None => BucketMembers::<T>::iter_prefix(bucket_id)
                .take(limit)
                .map(|(account, member)| (account, member.role))
                .collect(),
        }
    }

    /// Query bucket providers.
    ///
    /// Returns every primary, including one just added by
    /// `add_primary_provider` that has not received the bucket's data yet.
    pub fn query_bucket_providers(bucket_id: BucketId) -> Vec<T::AccountId> {
        Buckets::<T>::get(bucket_id)
            .map(|bucket| bucket.primary_providers.to_vec())
            .unwrap_or_default()
    }

    /// Query agreement information.
    pub fn query_agreement_info(
        bucket_id: BucketId,
        provider: &T::AccountId,
    ) -> Option<crate::runtime_api::AgreementResponse> {
        StorageAgreements::<T>::get(bucket_id, provider)
            .map(|agreement| agreement_to_response::<T>(bucket_id, provider, agreement))
    }

    /// Query all agreements for a bucket.
    pub fn query_bucket_agreements(
        bucket_id: BucketId,
    ) -> Vec<crate::runtime_api::AgreementResponse> {
        StorageAgreements::<T>::iter_prefix(bucket_id)
            .map(|(provider, agreement)| {
                agreement_to_response::<T>(bucket_id, &provider, agreement)
            })
            .collect()
    }

    /// Query all bucket IDs (paginated).
    pub fn query_bucket_ids(offset: u32, limit: u32) -> Vec<BucketId> {
        Buckets::<T>::iter_keys()
            .skip(offset as usize)
            .take(limit as usize)
            .collect()
    }

    /// Query all agreements for a provider.
    pub fn query_provider_agreements(
        provider: &T::AccountId,
    ) -> Vec<crate::runtime_api::AgreementResponse> {
        StorageAgreements::<T>::iter()
            .filter(|(_, p, _)| p == provider)
            .map(|(bucket_id, _, agreement)| {
                agreement_to_response::<T>(bucket_id, provider, agreement)
            })
            .collect()
    }

    /// Check that `provider` can claim `agreement` on `bucket_id` now: the
    /// owner's settlement window has passed and no challenge against the
    /// provider is pending for the bucket.
    pub(crate) fn ensure_claimable(
        bucket_id: BucketId,
        provider: &T::AccountId,
        agreement: &StorageAgreement<T>,
    ) -> DispatchResult {
        Self::ensure_claimable_at(
            bucket_id,
            provider,
            agreement,
            Self::current_anchor_block(),
            T::SettlementTimeout::get(),
        )
    }

    /// Check [`Self::ensure_claimable`] against `anchor_block` and
    /// `settlement_timeout`. A caller that checks many agreements reads both
    /// values once and passes them in.
    fn ensure_claimable_at(
        bucket_id: BucketId,
        provider: &T::AccountId,
        agreement: &StorageAgreement<T>,
        anchor_block: BlockNumberFor<T>,
        settlement_timeout: BlockNumberFor<T>,
    ) -> DispatchResult {
        // The provider must not claim and leave while it can still be slashed.
        ensure!(
            PendingChallengesByBucket::<T>::get(bucket_id, provider) == 0,
            Error::<T>::AgreementHasPendingChallenge
        );
        let settlement_deadline = agreement.expires_at.saturating_add(settlement_timeout);
        ensure!(
            anchor_block > settlement_deadline,
            Error::<T>::AgreementNotExpired
        );
        Ok(())
    }

    /// Query one page of the buckets whose agreement `provider` can claim
    /// now with `claim_expired_agreement`.
    ///
    /// Reads at most `limit` agreements of the provider, starting after the
    /// bucket `start_after`, and returns the claimable ones. The second value
    /// is the `start_after` of the next page, `None` after the last page. A
    /// page can be empty before the last page. `limit` is clamped to
    /// `1..=MAX_CLAIMABLE_AGREEMENTS_PAGE`.
    ///
    /// The page order is the storage key order, not the bucket id order.
    pub fn query_claimable_agreements(
        provider: &T::AccountId,
        start_after: Option<BucketId>,
        limit: u32,
    ) -> (Vec<BucketId>, Option<BucketId>) {
        let limit = limit.clamp(1, crate::runtime_api::MAX_CLAIMABLE_AGREEMENTS_PAGE) as usize;
        // TODO(#507): this iterates the agreements of every provider and
        // filters by `provider`. Iterate the provider's buckets from the
        // `ProviderBuckets` index instead.
        let agreements = match start_after {
            Some(bucket_id) => StorageAgreements::<T>::iter_from(
                StorageAgreements::<T>::hashed_key_for(bucket_id, provider),
            ),
            None => StorageAgreements::<T>::iter(),
        };
        let page: Vec<_> = agreements
            .filter(|(_, p, _)| p == provider)
            .take(limit)
            .collect();
        let next = (page.len() == limit)
            .then(|| page.last().map(|(bucket_id, _, _)| *bucket_id))
            .flatten();
        let anchor_block = Self::current_anchor_block();
        let settlement_timeout = T::SettlementTimeout::get();
        let claimable = page
            .into_iter()
            .filter(|(bucket_id, _, agreement)| {
                Self::ensure_claimable_at(
                    *bucket_id,
                    provider,
                    agreement,
                    anchor_block,
                    settlement_timeout,
                )
                .is_ok()
            })
            .map(|(bucket_id, _, _)| bucket_id)
            .collect();
        (claimable, next)
    }

    /// Query challenges expiring at a specific deadline. `block` is an anchor
    /// block (see [`Self::current_anchor_block`]), not a parachain height.
    pub fn query_challenges_at(
        block: BlockNumberFor<T>,
    ) -> Vec<crate::runtime_api::ChallengeResponse> {
        Challenges::<T>::iter_prefix(block)
            .map(|(index, challenge)| challenge_to_response::<T>(block, index, challenge))
            .collect()
    }

    /// Responses for the challenges with these ids, skipping ids with no
    /// `Challenges` entry.
    fn challenge_responses(
        ids: impl Iterator<Item = ChallengeId<BlockNumberFor<T>>>,
    ) -> Vec<crate::runtime_api::ChallengeResponse> {
        ids.filter_map(|id| {
            Challenges::<T>::get(id.deadline, id.index)
                .map(|c| challenge_to_response::<T>(id.deadline, id.index, c))
        })
        .collect()
    }

    /// The open and expired challenges against `provider`, at most `limit`
    /// (clamped to `MAX_CHALLENGES_PAGE`), in `ProviderChallenges` key order,
    /// starting after `start_after`.
    pub fn query_provider_challenges(
        provider: &T::AccountId,
        start_after: Option<ChallengeId<BlockNumberFor<T>>>,
        limit: u32,
    ) -> Vec<crate::runtime_api::ChallengeResponse> {
        let limit = limit.min(crate::runtime_api::MAX_CHALLENGES_PAGE) as usize;
        match start_after {
            Some(id) => Self::challenge_responses(
                ProviderChallenges::<T>::iter_key_prefix_from(
                    provider,
                    ProviderChallenges::<T>::hashed_key_for(provider, id),
                )
                .take(limit),
            ),
            None => Self::challenge_responses(
                ProviderChallenges::<T>::iter_key_prefix(provider).take(limit),
            ),
        }
    }

    /// The open and expired challenges `challenger` opened, at most `limit`
    /// (clamped to `MAX_CHALLENGES_PAGE`), in `ChallengerChallenges` key
    /// order, starting after `start_after`.
    pub fn query_challenger_challenges(
        challenger: &T::AccountId,
        start_after: Option<ChallengeId<BlockNumberFor<T>>>,
        limit: u32,
    ) -> Vec<crate::runtime_api::ChallengeResponse> {
        let limit = limit.min(crate::runtime_api::MAX_CHALLENGES_PAGE) as usize;
        match start_after {
            Some(id) => Self::challenge_responses(
                ChallengerChallenges::<T>::iter_key_prefix_from(
                    challenger,
                    ChallengerChallenges::<T>::hashed_key_for(challenger, id),
                )
                .take(limit),
            ),
            None => Self::challenge_responses(
                ChallengerChallenges::<T>::iter_key_prefix(challenger).take(limit),
            ),
        }
    }

    /// Check if provider can accept additional bytes.
    pub fn query_can_accept_bytes(provider: &T::AccountId, additional_bytes: u64) -> bool {
        Providers::<T>::get(provider)
            .is_some_and(|info| Self::ensure_can_commit_bytes(&info, additional_bytes).is_ok())
    }
}
