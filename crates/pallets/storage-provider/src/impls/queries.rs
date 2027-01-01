// SPDX-License-Identifier: Apache-2.0

use crate::*;
use alloc::vec::Vec;
use frame_support::pallet_prelude::*;
use sp_runtime::traits::Saturating;
use storage_primitives::BucketId;

use crate::runtime_api::{
    AgreementResponse, BucketResponse, ChallengeResponse, ProviderInfoResponse, ProviderStatsInfo,
};

fn challenge_to_response<T: Config>(
    deadline: BlockNumberFor<T>,
    index: u16,
    c: Challenge<T>,
) -> ChallengeResponse<T::AccountId, BalanceOf<T>, BlockNumberFor<T>> {
    ChallengeResponse {
        bucket_id: c.bucket_id,
        provider: c.provider,
        challenger: c.challenger,
        commitment: c.commitment,
        target: c.target,
        deadline,
        index,
        deposit: c.deposit,
        authorized: c.authorized,
    }
}

fn agreement_to_response<T: Config>(
    bucket_id: BucketId,
    provider: &T::AccountId,
    agreement: StorageAgreement<T>,
) -> AgreementResponse<T::AccountId, BalanceOf<T>, BlockNumberFor<T>> {
    AgreementResponse {
        bucket_id,
        agreement_id: agreement.agreement_id,
        owner: agreement.owner,
        provider: provider.clone(),
        max_bytes: agreement.max_bytes,
        payment_locked: agreement.payment_locked,
        price_per_byte: agreement.price_per_byte,
        expires_at: agreement.expires_at,
        extensions_blocked: agreement.extensions_blocked,
        role: agreement.role,
        started_at: agreement.started_at,
    }
}

type ProviderResponse<T> = ProviderInfoResponse<BalanceOf<T>, BlockNumberFor<T>>;

fn provider_to_response<T: Config>(info: ProviderInfo<T>) -> ProviderResponse<T> {
    let max_capacity = info.settings.max_capacity;
    let available_capacity = if max_capacity > 0 {
        Some(max_capacity.saturating_sub(info.committed_bytes))
    } else {
        None // Unlimited
    };

    ProviderInfoResponse {
        multiaddr: info.multiaddr.to_vec(),
        public_key: info.public_key.to_vec(),
        stake: info.stake,
        committed_bytes: info.committed_bytes,
        min_duration: info.settings.min_duration,
        max_duration: info.settings.max_duration,
        price_per_byte: info.settings.price_per_byte,
        accepting_primary: info.settings.accepting_primary,
        replica_sync_price: info.settings.replica_sync_price,
        accepting_extensions: info.settings.accepting_extensions,
        max_capacity,
        min_agreement_bytes: info.settings.min_agreement_bytes,
        available_capacity,
        stats: ProviderStatsInfo::from(&info.stats),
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
    pub fn query_provider_info(provider: &T::AccountId) -> Option<ProviderResponse<T>> {
        Providers::<T>::get(provider).map(provider_to_response::<T>)
    }

    /// Query all providers (paginated).
    pub fn query_providers(offset: u32, limit: u32) -> Vec<(T::AccountId, ProviderResponse<T>)> {
        Providers::<T>::iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(|(account, info)| (account, provider_to_response::<T>(info)))
            .collect()
    }

    /// Query bucket information.
    pub fn query_bucket_info(
        bucket_id: BucketId,
    ) -> Option<BucketResponse<T::AccountId, BlockNumberFor<T>>> {
        Buckets::<T>::get(bucket_id).map(|bucket| BucketResponse {
            bucket_id,
            member_count: bucket.member_count,
            admin_count: bucket.admin_count,
            frozen_start_seq: bucket.frozen_start_seq,
            min_providers: bucket.min_providers,
            primary_providers: bucket.primary_providers.to_vec(),
            snapshot: bucket.snapshot,
            total_snapshots: bucket.total_snapshots,
            visibility: bucket.visibility,
        })
    }

    /// Query a bucket's members, at most `limit`, in `BucketMembers` key order,
    /// starting after `start_after`. `MaxMembers` bounds the result.
    pub fn query_bucket_members(
        bucket_id: BucketId,
        start_after: Option<T::AccountId>,
        limit: u32,
    ) -> Vec<(T::AccountId, storage_primitives::Role)> {
        let members = match start_after {
            Some(account) => BucketMembers::<T>::iter_prefix_from(
                bucket_id,
                BucketMembers::<T>::hashed_key_for(bucket_id, account),
            ),
            None => BucketMembers::<T>::iter_prefix(bucket_id),
        };
        members
            .take(limit as usize)
            .map(|(account, member)| (account, member.role))
            .collect()
    }

    /// Query all providers of a bucket.
    pub fn query_bucket_providers(bucket_id: BucketId) -> Vec<T::AccountId> {
        StorageAgreements::<T>::iter_key_prefix(bucket_id).collect()
    }

    /// Query agreement information.
    pub fn query_agreement_info(
        bucket_id: BucketId,
        provider: &T::AccountId,
    ) -> Option<AgreementResponse<T::AccountId, BalanceOf<T>, BlockNumberFor<T>>> {
        StorageAgreements::<T>::get(bucket_id, provider)
            .map(|agreement| agreement_to_response::<T>(bucket_id, provider, agreement))
    }

    /// Query all agreements for a bucket.
    pub fn query_bucket_agreements(
        bucket_id: BucketId,
    ) -> Vec<AgreementResponse<T::AccountId, BalanceOf<T>, BlockNumberFor<T>>> {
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
    ) -> Vec<AgreementResponse<T::AccountId, BalanceOf<T>, BlockNumberFor<T>>> {
        StorageAgreements::<T>::iter()
            .filter(|(_, p, _)| p == provider)
            .map(|(bucket_id, _, agreement)| {
                agreement_to_response::<T>(bucket_id, provider, agreement)
            })
            .collect()
    }

    /// Check that `agreement` can be claimed now: the owner's settlement
    /// window has passed. An open challenge does not block the claim.
    pub(crate) fn ensure_claimable(agreement: &StorageAgreement<T>) -> DispatchResult {
        Self::ensure_claimable_at(
            agreement,
            Self::current_anchor_block(),
            T::SettlementTimeout::get(),
        )
    }

    /// Check [`Self::ensure_claimable`] against `anchor_block` and
    /// `settlement_timeout`. A caller that checks many agreements reads both
    /// values once and passes them in.
    fn ensure_claimable_at(
        agreement: &StorageAgreement<T>,
        anchor_block: BlockNumberFor<T>,
        settlement_timeout: BlockNumberFor<T>,
    ) -> DispatchResult {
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
            .filter(|(_, _, agreement)| {
                Self::ensure_claimable_at(agreement, anchor_block, settlement_timeout).is_ok()
            })
            .map(|(bucket_id, _, _)| bucket_id)
            .collect();
        (claimable, next)
    }

    /// Query challenges expiring at a specific deadline. `block` is an anchor
    /// block (see [`Self::current_anchor_block`]), not a parachain height.
    pub fn query_challenges_at(
        block: BlockNumberFor<T>,
    ) -> Vec<ChallengeResponse<T::AccountId, BalanceOf<T>, BlockNumberFor<T>>> {
        Challenges::<T>::iter_prefix(block)
            .map(|(index, challenge)| challenge_to_response::<T>(block, index, challenge))
            .collect()
    }

    /// Query all challenges for a specific bucket.
    pub fn query_bucket_challenges(
        bucket_id: BucketId,
    ) -> Vec<ChallengeResponse<T::AccountId, BalanceOf<T>, BlockNumberFor<T>>> {
        Challenges::<T>::iter()
            .filter(|(_, _, c)| c.bucket_id == bucket_id)
            .map(|(deadline, index, c)| challenge_to_response::<T>(deadline, index, c))
            .collect()
    }

    /// Challenges targeting a provider that it can still answer
    /// (`deadline >= current_anchor_block`). Expired ones are omitted; they
    /// wait for `resolve_expired_challenge`.
    pub fn query_provider_challenges(
        provider: &T::AccountId,
    ) -> Vec<ChallengeResponse<T::AccountId, BalanceOf<T>, BlockNumberFor<T>>> {
        let now = Self::current_anchor_block();
        Challenges::<T>::iter()
            .filter(|(deadline, _, c)| &c.provider == provider && *deadline >= now)
            .map(|(deadline, index, c)| challenge_to_response::<T>(deadline, index, c))
            .collect()
    }

    /// Query all challenges created by a specific challenger.
    pub fn query_challenger_challenges(
        challenger: &T::AccountId,
    ) -> Vec<ChallengeResponse<T::AccountId, BalanceOf<T>, BlockNumberFor<T>>> {
        Challenges::<T>::iter()
            .filter(|(_, _, c)| &c.challenger == challenger)
            .map(|(deadline, index, c)| challenge_to_response::<T>(deadline, index, c))
            .collect()
    }
}
