// SPDX-License-Identifier: Apache-2.0

//! Migrates storage version 2 to version 3, which stores bucket members in
//! [`BucketMembers`] instead of inside [`Bucket`].
//!
//! - Every member of a version 2 bucket becomes a `BucketMembers` entry with
//!   the same role, depositor and deposit ticket. The ticket is moved as it
//!   is, so the hold of the depositor does not change.
//! - `member_count` and `admin_count` of the bucket are set from the members.
//! - `MemberBuckets` has the same layout in both versions: the version 1 to 2
//!   migration already converted it, and this migration leaves it as it is.
//! - `AgreementOwners` is built from `StorageAgreements`.
//!
//! [`BucketMembers`]: crate::BucketMembers
//! [`Bucket`]: crate::Bucket

#[cfg(feature = "try-runtime")]
use crate::BalanceOf;
use crate::{
    BlockNumberFor, Bucket, BucketMembers, BucketSnapshot, Buckets, Config, Member, Pallet,
    StorageAgreements, TicketOf,
};
#[cfg(feature = "try-runtime")]
use alloc::vec::Vec;
use core::marker::PhantomData;
use frame_support::{
    migrations::VersionedMigration, pallet_prelude::*, traits::UncheckedOnRuntimeUpgrade,
};
#[cfg(feature = "try-runtime")]
use sp_runtime::Saturating;
use storage_primitives::{BucketId, Commitment, Role, Visibility};

/// The version 2 layouts.
pub(crate) mod v2 {
    use super::*;

    #[derive(Encode, Decode)]
    pub struct Member<T: Config> {
        pub account: T::AccountId,
        pub role: Role,
        pub depositor: T::AccountId,
        pub deposit: TicketOf<T>,
    }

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
}

/// Moves the members of every bucket into `BucketMembers`.
pub struct InnerMigrateV2ToV3<T>(PhantomData<T>);

impl<T: Config> UncheckedOnRuntimeUpgrade for InnerMigrateV2ToV3<T> {
    fn on_runtime_upgrade() -> Weight {
        let mut reads: u64 = 0;
        let mut writes: u64 = 0;

        Buckets::<T>::translate::<v2::Bucket<T>, _>(|bucket_id, old| {
            reads = reads.saturating_add(1);
            writes = writes.saturating_add(1);
            let member_count = old.members.len() as u32;
            let admin_count = old
                .members
                .iter()
                .filter(|member| member.role == Role::Admin)
                .count() as u32;
            for member in old.members {
                writes = writes.saturating_add(1);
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

        for (bucket_id, _provider, agreement) in StorageAgreements::<T>::iter() {
            reads = reads.saturating_add(1);
            writes = writes.saturating_add(1);
            Pallet::<T>::add_agreement_owner(bucket_id, &agreement.owner);
        }

        T::DbWeight::get().reads_writes(reads, writes)
    }

    #[cfg(feature = "try-runtime")]
    fn pre_upgrade() -> Result<Vec<u8>, sp_runtime::TryRuntimeError> {
        ensure!(
            v2::Buckets::<T>::iter_keys().count() == v2::Buckets::<T>::iter_values().count(),
            "a version 2 Buckets entry does not decode"
        );
        ensure!(
            !BucketMembers::<T>::iter().any(|_| true),
            "BucketMembers already has entries"
        );
        let mut members: u64 = 0;
        let mut deposits = BalanceOf::<T>::default();
        for (_bucket_id, bucket) in v2::Buckets::<T>::iter() {
            for member in bucket.members.iter() {
                members = members.saturating_add(1);
                deposits = deposits.saturating_add(ticket_amount::<T>(&member.deposit)?);
            }
        }
        Ok((members, deposits).encode())
    }

    #[cfg(feature = "try-runtime")]
    fn post_upgrade(state: Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
        let (members, deposits): (u64, BalanceOf<T>) =
            Decode::decode(&mut &state[..]).map_err(|_| "pre_upgrade state does not decode")?;
        ensure!(
            BucketMembers::<T>::iter().count() as u64 == members,
            "BucketMembers does not contain every version 2 member"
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
        Pallet::<T>::do_try_state()
    }
}

#[cfg(feature = "try-runtime")]
fn ticket_amount<T: Config>(
    ticket: &TicketOf<T>,
) -> Result<BalanceOf<T>, sp_runtime::TryRuntimeError> {
    BalanceOf::<T>::decode(&mut &ticket.encode()[..])
        .map_err(|_| "storage-deposit ticket does not decode as a balance".into())
}

/// Migrates storage version 2 to 3; a no-op on any other version. See the
/// module documentation for what it does.
pub type MigrateV2ToV3<T> = VersionedMigration<
    2,
    3,
    InnerMigrateV2ToV3<T>,
    Pallet<T>,
    <T as frame_system::Config>::DbWeight,
>;
