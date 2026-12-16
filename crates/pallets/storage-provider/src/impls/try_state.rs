// SPDX-License-Identifier: Apache-2.0

//! `try_state` invariant checks. They assert config and cross-storage
//! invariants against live state, catching violations that `integrity_test`
//! (build-time only) and the extrinsic guards (bypassed by
//! `setStorage`/migrations) cannot. The `Hooks::try_state` hook invoking them
//! on every block / runtime-upgrade dry-run is still gated by `try-runtime`,
//! but the checks themselves are always compiled and callable.
//!
//! Read-only, never panics: a violated invariant returns `TryRuntimeError`.

use crate::*;
use alloc::collections::{BTreeMap, BTreeSet};
use frame_support::{pallet_prelude::*, traits::fungible::InspectHold};
use sp_runtime::{
    traits::{Saturating, Zero},
    TryRuntimeError,
};
use storage_primitives::{BucketId, Role};

impl<T: Config> Pallet<T> {
    /// Checks the pallet's storage invariants; run by `try-runtime`.
    pub fn do_try_state() -> Result<(), TryRuntimeError> {
        Self::check_config()?;
        Self::check_pending_challenges()?;
        Self::check_challenge_indexes()?;
        Self::check_committed_bytes()?;
        Self::check_buckets_and_membership()?;
        Self::check_holds_back_bookkeeping()?;
        Self::check_storage_deposits()?;
        Self::check_no_empty_index_entries()?;
        Self::check_agreement_nonce_owners_exist()?;
        Self::check_agreement_owners()?;
        Ok(())
    }

    /// `AgreementOwners` equals the number of agreements each account owns
    /// on each bucket, with no entry at zero.
    fn check_agreement_owners() -> Result<(), TryRuntimeError> {
        let mut expected: BTreeMap<(BucketId, T::AccountId), u32> = BTreeMap::new();
        for (bucket_id, _provider, agreement) in StorageAgreements::<T>::iter() {
            let count = expected.entry((bucket_id, agreement.owner)).or_default();
            *count = count.saturating_add(1);
        }
        for (bucket_id, owner, count) in AgreementOwners::<T>::iter() {
            ensure!(
                expected.remove(&(bucket_id, owner)) == Some(count),
                "AgreementOwners count does not match the owner's agreements"
            );
        }
        ensure!(
            expected.is_empty(),
            "AgreementOwners is missing an agreement owner"
        );
        Ok(())
    }

    /// For every account, the storage-deposit tickets stored in its provider
    /// record, the buckets it created, the member entries it paid for and
    /// the agreements it opened add up to its `StorageDeposit` hold; an
    /// account with no tickets holds nothing. A ticket is read as the held
    /// amount, which is what a `HoldConsideration` ticket encodes.
    fn check_storage_deposits() -> Result<(), TryRuntimeError> {
        let mut deposit_by_account: BTreeMap<T::AccountId, BalanceOf<T>> = BTreeMap::new();
        let mut add = |who: &T::AccountId, ticket: &TicketOf<T>| -> Result<(), TryRuntimeError> {
            let amount = BalanceOf::<T>::decode(&mut &ticket.encode()[..])
                .map_err(|_| {
                    "storage-deposit ticket does not decode as a balance; Config::StorageDeposit must encode the held amount"
                })?;
            let total = deposit_by_account.entry(who.clone()).or_default();
            *total = total.saturating_add(amount);
            Ok(())
        };
        for (provider, info) in Providers::<T>::iter() {
            add(&provider, &info.deposit)?;
        }
        for (_bucket_id, bucket) in Buckets::<T>::iter() {
            add(&bucket.creator, &bucket.deposit)?;
        }
        for (_bucket_id, _account, member) in BucketMembers::<T>::iter() {
            add(&member.depositor, &member.deposit)?;
        }
        for (_bucket_id, _provider, agreement) in StorageAgreements::<T>::iter() {
            add(&agreement.depositor, &agreement.deposit)?;
        }
        for who in frame_system::Account::<T>::iter_keys() {
            let expected = deposit_by_account.get(&who).copied().unwrap_or_default();
            let held = T::Currency::balance_on_hold(&HoldReason::StorageDeposit.into(), &who);
            ensure!(
                held == expected,
                "StorageDeposit hold does not equal the sum of the account's tickets in Providers, Buckets (creator and members) and StorageAgreements"
            );
        }
        Ok(())
    }

    /// Per-bucket pending-challenge counters and reverse-index vectors are
    /// deleted when they reach zero or empty. A leftover entry is state nobody paid for,
    /// and a stale pending entry would block its bucket's deletion.
    fn check_no_empty_index_entries() -> Result<(), TryRuntimeError> {
        ensure!(
            PendingChallengesByBucket::<T>::iter_values().all(|count| count > 0),
            "PendingChallengesByBucket entry with a zero count"
        );
        ensure!(
            MemberBuckets::<T>::iter_values().all(|buckets| !buckets.is_empty()),
            "MemberBuckets entry with no buckets"
        );
        Ok(())
    }

    /// What the pallet records as immobilised is exactly what is held, under
    /// the right reason, on the right account.
    ///
    /// Exact in both directions: each reason has one producer, and the sums
    /// aggregate per account. A record with no funds behind it and an
    /// under-released hold are both bugs; only `==` catches the second.
    /// Blind spot: accounts are visited via the pallet's records (holds
    /// cannot be enumerated), so a hold on an account with no records
    /// escapes the check.
    fn check_holds_back_bookkeeping() -> Result<(), TryRuntimeError> {
        for (provider, info) in Providers::<T>::iter() {
            let held = T::Currency::balance_on_hold(&HoldReason::ProviderStake.into(), &provider);
            ensure!(
                held == info.stake,
                "ProviderStake hold does not match the recorded provider stake"
            );
        }

        let mut escrow_by_owner: BTreeMap<T::AccountId, BalanceOf<T>> = BTreeMap::new();
        for (_bucket_id, _provider, agreement) in StorageAgreements::<T>::iter() {
            let owed = agreement.escrow();
            let total = escrow_by_owner.entry(agreement.owner).or_default();
            *total = total.saturating_add(owed);
        }
        for (owner, expected) in escrow_by_owner {
            let held = T::Currency::balance_on_hold(&HoldReason::AgreementPayment.into(), &owner);
            ensure!(
                held == expected,
                "AgreementPayment hold does not match the recorded agreement escrow"
            );
        }

        let mut deposit_by_challenger: BTreeMap<T::AccountId, BalanceOf<T>> = BTreeMap::new();
        for (_deadline, _index, challenge) in Challenges::<T>::iter() {
            let total = deposit_by_challenger
                .entry(challenge.challenger)
                .or_default();
            *total = total.saturating_add(challenge.deposit);
        }
        for (challenger, expected) in deposit_by_challenger {
            let held =
                T::Currency::balance_on_hold(&HoldReason::ChallengeDeposit.into(), &challenger);
            ensure!(
                held == expected,
                "ChallengeDeposit hold does not match the recorded challenge deposits"
            );
        }

        Ok(())
    }

    /// Every `AgreementNonces` entry belongs to an existing account. The
    /// entry is removed when `frame_system` reaps the account, through the
    /// `OnKilledAccount` impl of this pallet. A runtime that does not set
    /// `frame_system::Config::OnKilledAccount` to this pallet leaves entries
    /// behind, and this check reports them.
    fn check_agreement_nonce_owners_exist() -> Result<(), TryRuntimeError> {
        for (owner, _nonce) in AgreementNonces::<T>::iter() {
            ensure!(
                frame_system::Pallet::<T>::account_exists(&owner),
                "AgreementNonces entry exists for an account that does not exist"
            );
        }
        Ok(())
    }

    /// Config invariants, checked by `integrity_test` and `try_state`.
    pub(crate) fn check_config() -> Result<(), TryRuntimeError> {
        ensure!(
            !T::SettlementTimeout::get().is_zero(),
            "SettlementTimeout must be non-zero"
        );
        ensure!(
            T::MaxChunkSize::get() >= storage_primitives::DEFAULT_CHUNK_SIZE,
            "MaxChunkSize must be >= DEFAULT_CHUNK_SIZE"
        );
        ensure!(
            T::AnchorBlockTimeMillis::get() > 0,
            "AnchorBlockTimeMillis must be non-zero"
        );
        Ok(())
    }

    /// Each provider's `pending_challenges` equals the number of `Challenges`
    /// entries naming it.
    fn check_pending_challenges() -> Result<(), TryRuntimeError> {
        let mut counted: BTreeMap<T::AccountId, u32> = BTreeMap::new();
        for (_deadline, _index, challenge) in Challenges::<T>::iter() {
            *counted.entry(challenge.provider).or_default() += 1;
        }
        for (who, info) in Providers::<T>::iter() {
            ensure!(
                info.pending_challenges == counted.remove(&who).unwrap_or_default(),
                "ProviderInfo.pending_challenges does not equal the provider's Challenges count"
            );
        }
        ensure!(
            counted.is_empty(),
            "Challenges entry names a provider without a record"
        );
        Ok(())
    }

    /// `ProviderChallenges` and `ChallengerChallenges` contain exactly one
    /// entry per `Challenges` entry, under the challenge's provider and
    /// challenger.
    fn check_challenge_indexes() -> Result<(), TryRuntimeError> {
        let mut count: u32 = 0;
        for (deadline, index, challenge) in Challenges::<T>::iter() {
            let id = ChallengeId { deadline, index };
            ensure!(
                ProviderChallenges::<T>::contains_key(&challenge.provider, id),
                "Challenges entry missing from ProviderChallenges"
            );
            ensure!(
                ChallengerChallenges::<T>::contains_key(&challenge.challenger, id),
                "Challenges entry missing from ChallengerChallenges"
            );
            count += 1;
        }
        ensure!(
            ProviderChallenges::<T>::iter_keys().count() as u32 == count,
            "ProviderChallenges entry with no Challenges entry"
        );
        ensure!(
            ChallengerChallenges::<T>::iter_keys().count() as u32 == count,
            "ChallengerChallenges entry with no Challenges entry"
        );
        Ok(())
    }

    /// Each provider's `committed_bytes` equals the sum of `max_bytes`
    /// over all its storage agreements (the accounting that gates capacity and
    /// required stake).
    fn check_committed_bytes() -> Result<(), TryRuntimeError> {
        let mut summed: BTreeMap<T::AccountId, u64> = BTreeMap::new();
        for (_bucket_id, provider, agreement) in StorageAgreements::<T>::iter() {
            let entry = summed.entry(provider).or_default();
            *entry = entry
                .checked_add(agreement.max_bytes)
                .ok_or("committed_bytes sum overflows u64")?;
        }
        // Every provider with agreements is registered, with matching committed_bytes.
        for (provider, committed) in summed.iter() {
            let info = Providers::<T>::get(provider)
                .ok_or("storage agreement exists for an unregistered provider")?;
            ensure!(
                info.committed_bytes == *committed,
                "provider committed_bytes != sum of agreement max_bytes"
            );
        }
        // A registered provider with no agreements has zero committed_bytes.
        for (provider, info) in Providers::<T>::iter() {
            if !summed.contains_key(&provider) {
                ensure!(
                    info.committed_bytes == 0,
                    "registered provider has committed_bytes but no agreements"
                );
            }
        }
        Ok(())
    }

    /// Per bucket, `primary_providers` has no duplicates and equals
    /// exactly the set of `Primary`-role agreement providers, and the
    /// snapshot signer bitfield has one bit per primary provider.
    /// `member_count` and `admin_count` equal the bucket's `BucketMembers`
    /// entries, with at least one admin and at most `MaxMembers` members.
    /// `MemberBuckets` is the correct and complete reverse index of
    /// bucket membership, with no duplicates.
    fn check_buckets_and_membership() -> Result<(), TryRuntimeError> {
        // Decode the reverse index once, up front, rejecting duplicate bucket
        // ids as we build it. The forward check below looks up each bucket
        // member's entry: calling `MemberBuckets::get` per member would
        // re-decode a member's (potentially large) bucket list once per bucket
        // it belongs to — an N+1 with quadratic decode cost. The reverse check
        // already needs a full pass over `MemberBuckets`, so materialising the
        // map here is effectively free, and both directions then check against
        // it in memory.
        let mut member_index: BTreeMap<T::AccountId, BTreeSet<BucketId>> = BTreeMap::new();
        for (account, buckets) in MemberBuckets::<T>::iter() {
            let mut indexed = BTreeSet::new();
            for bucket_id in buckets.iter() {
                ensure!(
                    indexed.insert(*bucket_id),
                    "duplicate bucket id in MemberBuckets entry"
                );
            }
            member_index.insert(account, indexed);
        }

        for (bucket_id, bucket) in Buckets::<T>::iter() {
            // No duplicates, and exactly the Primary-role agreement providers.
            let declared: BTreeSet<T::AccountId> =
                bucket.primary_providers.iter().cloned().collect();
            ensure!(
                declared.len() == bucket.primary_providers.len(),
                "duplicate entry in bucket primary_providers"
            );
            let primaries: BTreeSet<T::AccountId> = StorageAgreements::<T>::iter_prefix(bucket_id)
                .filter(|(_p, a)| matches!(a.role, ProviderRole::Primary))
                .map(|(p, _a)| p)
                .collect();
            ensure!(
                declared == primaries,
                "primary_providers does not match Primary-role agreements for bucket"
            );
            if let Some(snapshot) = bucket.snapshot.as_ref() {
                ensure!(
                    snapshot.primary_signers.len() == bucket.primary_providers.len(),
                    "snapshot primary_signers length does not match primary_providers"
                );
            }
        }

        let mut counts: BTreeMap<BucketId, (u32, u32)> = BTreeMap::new();
        for (bucket_id, account, member) in BucketMembers::<T>::iter() {
            let (members, admins) = counts.entry(bucket_id).or_default();
            *members = members.saturating_add(1);
            if matches!(member.role, Role::Admin) {
                *admins = admins.saturating_add(1);
            }
            ensure!(
                member_index
                    .get(&account)
                    .is_some_and(|buckets| buckets.contains(&bucket_id)),
                "bucket member missing from MemberBuckets reverse index"
            );
        }

        for (bucket_id, bucket) in Buckets::<T>::iter() {
            let (members, admins) = counts.get(&bucket_id).copied().unwrap_or_default();
            ensure!(
                bucket.member_count == members,
                "bucket member_count does not match its BucketMembers entries"
            );
            ensure!(
                bucket.admin_count == admins,
                "bucket admin_count does not match its Admin BucketMembers entries"
            );
            ensure!(bucket.admin_count >= 1, "bucket has no admin");
            ensure!(
                bucket.member_count <= T::MaxMembers::get(),
                "bucket member_count exceeds MaxMembers"
            );
        }
        for bucket_id in counts.keys() {
            ensure!(
                Buckets::<T>::contains_key(bucket_id),
                "BucketMembers entry exists for a non-existent bucket"
            );
        }

        // Reverse: every reverse-index entry is a real membership.
        for (account, buckets) in member_index.iter() {
            for bucket_id in buckets {
                ensure!(
                    Buckets::<T>::contains_key(bucket_id),
                    "MemberBuckets references a non-existent bucket"
                );
                ensure!(
                    BucketMembers::<T>::contains_key(bucket_id, account),
                    "MemberBuckets entry is not an actual member of the bucket"
                );
            }
        }
        Ok(())
    }
}
