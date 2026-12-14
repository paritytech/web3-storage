// SPDX-License-Identifier: Apache-2.0

//! Migrates storage version 1, written by release v0.5.3-paseo (spec 5003),
//! to version 2, which ends two-step provider deregistration, adds `kind`
//! to [`Challenge`] and stores bucket members in [`BucketMembers`] instead of
//! inside [`Bucket`].
//!
//! - `ProviderInfo.deregister_at` is dropped. A provider that announced
//!   deregistration keeps `accepting_primary` and `accepting_extensions` as
//!   they are, so it does not accept agreements it has not agreed to again.
//! - The `PendingChallenges` map moves into `ProviderInfo.pending_challenges`
//!   and the map is cleared. `PendingChallengesByBucket` is unchanged.
//! - Every open challenge gets a [`ChallengeKind`].
//! - `MemberBuckets` changes from a map of account to bucket ids into a
//!   double map keyed by account and bucket id. The old map and the new double
//!   map share one storage prefix, so the migration drains the old entries
//!   into memory first and then writes one key per bucket id. The memory use is
//!   at most the size of the old index. The bound on bucket ids per account
//!   is gone.
//!
//! Version 1 did not record which call created a challenge. It accepted the
//! `Deleted` and `Superseded` responses from a provider with a primary
//! agreement on the bucket and rejected both from any other provider. The
//! migration keeps these rules for the open challenges: a challenge against a
//! provider with a primary agreement on the bucket becomes
//! [`ChallengeKind::Offchain`], and every other challenge becomes
//! [`ChallengeKind::Replica`].
//!
//! A challenge that `challenge_checkpoint` created before the upgrade
//! therefore still accepts `Superseded` until its deadline. The migration
//! cannot tell it from an off-chain challenge. With the kind `Checkpoint` for
//! both, a primary that pruned a superseded off-chain commitment could not
//! answer a challenge on it.
//!
//! - Every member of a version 1 bucket becomes a `BucketMembers` entry with
//!   the same role, depositor and deposit ticket. The ticket is moved as it
//!   is, so the hold of the depositor does not change.
//! - `member_count` and `admin_count` of the bucket are set from the members.
//! - `AgreementOwners` is built from `StorageAgreements`.

use crate::{
    BalanceOf, BlockNumberFor, Bucket, BucketMembers, BucketSnapshot, Buckets, Challenge,
    ChallengeKind, Challenges, Config, Member, MemberBuckets, Pallet, ProviderInfo, ProviderRole,
    ProviderSettings, ProviderStats, Providers, StorageAgreements, TicketOf,
};
use alloc::vec::Vec;
use core::marker::PhantomData;
use frame_support::{
    migrations::VersionedMigration, pallet_prelude::*, traits::UncheckedOnRuntimeUpgrade,
};
#[cfg(feature = "try-runtime")]
use sp_runtime::Saturating;
use storage_primitives::{BucketId, ChunkLocation, Commitment, Role, Visibility};

/// The version 1 layouts, decoded from what spec 5003 stored.
pub(crate) mod v1 {
    use super::*;

    #[derive(Encode, Decode)]
    pub struct ProviderInfo<T: Config> {
        pub multiaddr: BoundedVec<u8, T::MaxMultiaddrLength>,
        pub public_key: BoundedVec<u8, ConstU32<64>>,
        pub stake: BalanceOf<T>,
        pub committed_bytes: u64,
        pub settings: ProviderSettings<T>,
        pub stats: ProviderStats<T>,
        pub deregister_at: Option<BlockNumberFor<T>>,
        pub deposit: TicketOf<T>,
    }

    /// `Challenge` of storage version 1.
    #[derive(Encode, Decode)]
    pub struct Challenge<T: Config> {
        pub bucket_id: BucketId,
        pub provider: T::AccountId,
        pub challenger: T::AccountId,
        pub commitment: Commitment,
        pub target: ChunkLocation,
        pub deposit: BalanceOf<T>,
        pub authorized: bool,
        pub created_at: BlockNumberFor<T>,
    }

    /// `Member` of storage version 1, stored inside [`Bucket`].
    #[derive(Encode, Decode)]
    pub struct Member<T: Config> {
        pub account: T::AccountId,
        pub role: Role,
        pub depositor: T::AccountId,
        pub deposit: TicketOf<T>,
    }

    /// `Bucket` of storage version 1, with its members inline.
    #[derive(Encode, Decode)]
    pub struct Bucket<T: Config> {
        pub members: BoundedVec<Member<T>, T::MaxMembers>,
        pub visibility: Visibility,
        pub frozen_start_seq: Option<u64>,
        pub min_providers: u32,
        pub primary_providers: BoundedVec<T::AccountId, T::MaxPrimaryProviders>,
        pub snapshot: Option<BucketSnapshot<BlockNumberFor<T>>>,
        pub historical_roots: [(u32, Commitment); 6],
        pub total_snapshots: u32,
        pub creator: T::AccountId,
        pub deposit: TicketOf<T>,
    }

    #[frame_support::storage_alias]
    pub type Buckets<T: Config> = StorageMap<Pallet<T>, Blake2_128Concat, BucketId, Bucket<T>>;

    /// `MemberBuckets` of storage version 1: one entry per account. Version 2
    /// writes a double map under the same prefix.
    #[frame_support::storage_alias]
    pub type MemberBuckets<T: Config> = StorageMap<
        Pallet<T>,
        Blake2_128Concat,
        <T as frame_system::Config>::AccountId,
        Vec<BucketId>,
        ValueQuery,
    >;

    #[frame_support::storage_alias]
    pub type Providers<T: Config> = StorageMap<
        Pallet<T>,
        Blake2_128Concat,
        <T as frame_system::Config>::AccountId,
        ProviderInfo<T>,
    >;

    #[frame_support::storage_alias]
    pub type PendingChallenges<T: Config> = StorageMap<
        Pallet<T>,
        Blake2_128Concat,
        <T as frame_system::Config>::AccountId,
        u32,
        ValueQuery,
    >;
}

/// What `pre_upgrade` records: each provider with its old `PendingChallenges`
/// count, the challenge count, the bucket member count, the sum of member
/// deposits and the `MemberBuckets` bucket id count.
#[cfg(feature = "try-runtime")]
type PreUpgradeState<T> = (
    Vec<(<T as frame_system::Config>::AccountId, u32)>,
    u64,
    u64,
    BalanceOf<T>,
    u64,
);

/// The version 1 to 2 migration, without the storage version check. Use
/// [`MigrateV1ToV2`].
pub struct InnerMigrateV1ToV2<T>(PhantomData<T>);

impl<T: Config> UncheckedOnRuntimeUpgrade for InnerMigrateV1ToV2<T> {
    fn on_runtime_upgrade() -> Weight {
        let mut providers: u64 = 0;
        Providers::<T>::translate::<v1::ProviderInfo<T>, _>(|who, old| {
            providers += 1;
            Some(ProviderInfo {
                multiaddr: old.multiaddr,
                public_key: old.public_key,
                stake: old.stake,
                committed_bytes: old.committed_bytes,
                settings: old.settings,
                stats: old.stats,
                pending_challenges: v1::PendingChallenges::<T>::get(&who),
                deposit: old.deposit,
            })
        });
        let cleared = v1::PendingChallenges::<T>::clear(u32::MAX, None);

        let mut challenges: u64 = 0;
        Challenges::<T>::translate::<v1::Challenge<T>, _>(|_, _, old| {
            challenges += 1;
            let primary = StorageAgreements::<T>::get(old.bucket_id, &old.provider)
                .is_some_and(|agreement| matches!(agreement.role, ProviderRole::Primary));
            Some(Challenge {
                bucket_id: old.bucket_id,
                provider: old.provider,
                challenger: old.challenger,
                commitment: old.commitment,
                kind: if primary {
                    ChallengeKind::Offchain
                } else {
                    ChallengeKind::Replica
                },
                target: old.target,
                deposit: old.deposit,
                authorized: old.authorized,
                created_at: old.created_at,
            })
        });

        // Each bucket costs one read and one write, plus one write per member.
        let mut buckets: u64 = 0;
        let mut members: u64 = 0;
        Buckets::<T>::translate::<v1::Bucket<T>, _>(|bucket_id, old| {
            buckets += 1;
            let member_count = old.members.len() as u32;
            let admin_count = old
                .members
                .iter()
                .filter(|member| member.role == Role::Admin)
                .count() as u32;
            for member in old.members {
                members += 1;
                BucketMembers::<T>::insert(
                    bucket_id,
                    member.account,
                    Member {
                        role: member.role,
                        depositor: member.depositor,
                        deposit: member.deposit,
                    },
                );
            }
            Some(Bucket {
                member_count,
                admin_count,
                visibility: old.visibility,
                frozen_start_seq: old.frozen_start_seq,
                min_providers: old.min_providers,
                primary_providers: old.primary_providers,
                snapshot: old.snapshot,
                historical_roots: old.historical_roots,
                total_snapshots: old.total_snapshots,
                creator: old.creator,
                deposit: old.deposit,
            })
        });

        let mut agreements: u64 = 0;
        for (bucket_id, _provider, agreement) in StorageAgreements::<T>::iter() {
            agreements += 1;
            Pallet::<T>::add_agreement_owner(bucket_id, &agreement.owner);
        }

        // The drain must finish before the first write: a new key shares the
        // prefix of the old entries and would be drained as one.
        let old_index: Vec<(T::AccountId, Vec<BucketId>)> =
            v1::MemberBuckets::<T>::drain().collect();
        let mut index_keys: u64 = 0;
        for (account, bucket_ids) in &old_index {
            for bucket_id in bucket_ids {
                index_keys = index_keys.saturating_add(1);
                MemberBuckets::<T>::insert(account, bucket_id, ());
            }
        }
        let index_accounts = old_index.len() as u64;

        // Each provider costs two reads (the provider and its old
        // `PendingChallenges` entry) and one write. Each challenge costs two
        // reads (the challenge and its agreement) and one write. Each
        // agreement costs one read and one write. Each `MemberBuckets` account
        // costs one read and one removal, and each of its bucket ids one write.
        T::DbWeight::get().reads_writes(
            providers
                .saturating_mul(2)
                .saturating_add(u64::from(cleared.loops))
                .saturating_add(challenges.saturating_mul(2))
                .saturating_add(buckets)
                .saturating_add(agreements)
                .saturating_add(index_accounts),
            providers
                .saturating_add(u64::from(cleared.unique))
                .saturating_add(challenges)
                .saturating_add(buckets)
                .saturating_add(members)
                .saturating_add(agreements)
                .saturating_add(index_accounts)
                .saturating_add(index_keys),
        )
    }

    #[cfg(feature = "try-runtime")]
    fn pre_upgrade() -> Result<Vec<u8>, sp_runtime::TryRuntimeError> {
        ensure!(
            v1::Providers::<T>::iter_keys().count() == v1::Providers::<T>::iter_values().count(),
            "a version 1 Providers entry does not decode"
        );
        let pending: Vec<(T::AccountId, u32)> = v1::Providers::<T>::iter_keys()
            .map(|who| {
                let count = v1::PendingChallenges::<T>::get(&who);
                (who, count)
            })
            .collect();
        let challenges = Challenges::<T>::iter_keys().count() as u64;
        ensure!(
            v1::Buckets::<T>::iter_keys().count() == v1::Buckets::<T>::iter_values().count(),
            "a version 1 Buckets entry does not decode"
        );
        ensure!(
            !BucketMembers::<T>::iter().any(|_| true),
            "BucketMembers already has entries"
        );
        let mut members: u64 = 0;
        let mut deposits = BalanceOf::<T>::default();
        for (_bucket_id, bucket) in v1::Buckets::<T>::iter() {
            for member in bucket.members.iter() {
                members = members.saturating_add(1);
                deposits = deposits.saturating_add(ticket_amount::<T>(&member.deposit)?);
            }
        }
        ensure!(
            v1::MemberBuckets::<T>::iter_keys().count()
                == v1::MemberBuckets::<T>::iter_values().count(),
            "a version 1 MemberBuckets entry does not decode"
        );
        let member_buckets: u64 = v1::MemberBuckets::<T>::iter_values()
            .map(|bucket_ids| bucket_ids.len() as u64)
            .sum();
        Ok((pending, challenges, members, deposits, member_buckets).encode())
    }

    #[cfg(feature = "try-runtime")]
    fn post_upgrade(state: Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
        let (pending, challenges, members, deposits, member_buckets): PreUpgradeState<T> =
            Decode::decode(&mut &state[..]).map_err(|_| "pre_upgrade state does not decode")?;
        ensure!(
            Providers::<T>::iter_keys().count() == Providers::<T>::iter_values().count(),
            "a Providers entry does not decode"
        );
        ensure!(
            Providers::<T>::iter_keys().count() == pending.len(),
            "the number of providers changed"
        );
        for (who, count) in pending {
            let provider = Providers::<T>::get(&who).ok_or("a provider was removed")?;
            ensure!(
                provider.pending_challenges == count,
                "pending_challenges differs from the old PendingChallenges entry"
            );
        }
        ensure!(
            v1::PendingChallenges::<T>::iter_keys().next().is_none(),
            "the old PendingChallenges map is not empty"
        );
        ensure!(
            Challenges::<T>::iter_values().count() as u64 == challenges,
            "a Challenges entry does not decode"
        );
        ensure!(
            BucketMembers::<T>::iter().count() as u64 == members,
            "BucketMembers does not contain every version 1 member"
        );
        let mut migrated_deposits = BalanceOf::<T>::default();
        for (_bucket_id, _account, member) in BucketMembers::<T>::iter() {
            migrated_deposits =
                migrated_deposits.saturating_add(ticket_amount::<T>(&member.deposit)?);
        }
        ensure!(
            migrated_deposits == deposits,
            "member deposits changed during the migration"
        );
        let counted: u64 = Buckets::<T>::iter_values()
            .map(|bucket| u64::from(bucket.member_count))
            .sum();
        ensure!(
            counted == members,
            "the sum of bucket member_count does not equal the member total"
        );
        ensure!(
            MemberBuckets::<T>::iter_keys().count() as u64 == member_buckets,
            "MemberBuckets does not have one key per version 1 bucket id"
        );
        Ok(())
    }
}

#[cfg(feature = "try-runtime")]
fn ticket_amount<T: Config>(
    ticket: &TicketOf<T>,
) -> Result<BalanceOf<T>, sp_runtime::TryRuntimeError> {
    BalanceOf::<T>::decode(&mut &ticket.encode()[..])
        .map_err(|_| "storage-deposit ticket does not decode as a balance".into())
}

/// Migrates storage version 1 to 2; a no-op on any other version. See the
/// module documentation for what it does.
pub type MigrateV1ToV2<T> = VersionedMigration<
    1,
    2,
    InnerMigrateV1ToV2<T>,
    Pallet<T>,
    <T as frame_system::Config>::DbWeight,
>;
