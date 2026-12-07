// SPDX-License-Identifier: Apache-2.0

//! Migrates storage version 1 to version 2, which gives every agreement an
//! id that is unique within its bucket.
//!
//! - Every agreement gets an `agreement_id`, counted from 0 within its bucket
//!   in storage iteration order.
//! - Every bucket's `next_agreement_id` is the number of its agreements.
//! - Every open challenge gets the `agreement_id` of the challenged
//!   provider's agreement.
//! - Storage deposits keep their amounts. A migrated bucket or agreement
//!   record is 4 bytes larger than the footprint its deposit paid for.
//!
//! Version 2 also changes the signed payloads, which are not stored. A
//! commitment signature made before the upgrade does not verify after it.

use crate::{
    BalanceOf, BlockNumberFor, Bucket, BucketSnapshot, Buckets, Challenge, Challenges, Config,
    Member, Pallet, ProviderRole, StorageAgreement, StorageAgreements, TicketOf,
};
use alloc::collections::BTreeMap;
#[cfg(feature = "try-runtime")]
use alloc::vec::Vec;
use core::marker::PhantomData;
use frame_support::{
    migrations::VersionedMigration, pallet_prelude::*, traits::UncheckedOnRuntimeUpgrade,
};
use storage_primitives::{AgreementId, BucketId, ChunkLocation, Commitment, Visibility};

/// The version 1 layouts of the values that version 2 changes.
pub(crate) mod v1 {
    use super::*;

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

    #[derive(Encode, Decode)]
    pub struct StorageAgreement<T: Config> {
        pub owner: T::AccountId,
        pub max_bytes: u64,
        pub payment_locked: BalanceOf<T>,
        pub price_per_byte: BalanceOf<T>,
        pub expires_at: BlockNumberFor<T>,
        pub extensions_blocked: bool,
        pub role: ProviderRole<BalanceOf<T>, BlockNumberFor<T>>,
        pub started_at: BlockNumberFor<T>,
        pub depositor: T::AccountId,
        pub deposit: TicketOf<T>,
    }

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
}

/// The version 1 to 2 migration, without the storage version check. Use
/// [`MigrateV1ToV2`].
pub struct InnerMigrateV1ToV2<T>(PhantomData<T>);

impl<T: Config> UncheckedOnRuntimeUpgrade for InnerMigrateV1ToV2<T> {
    fn on_runtime_upgrade() -> Weight {
        let mut next_ids = BTreeMap::<BucketId, u32>::new();
        let mut reads: u64 = 0;
        let mut writes: u64 = 0;

        StorageAgreements::<T>::translate::<v1::StorageAgreement<T>, _>(|bucket_id, _, old| {
            reads += 1;
            writes += 1;
            let next = next_ids.entry(bucket_id).or_default();
            let agreement_id = AgreementId(*next);
            *next = next.saturating_add(1);
            Some(StorageAgreement {
                agreement_id,
                owner: old.owner,
                max_bytes: old.max_bytes,
                payment_locked: old.payment_locked,
                price_per_byte: old.price_per_byte,
                expires_at: old.expires_at,
                extensions_blocked: old.extensions_blocked,
                role: old.role,
                started_at: old.started_at,
                depositor: old.depositor,
                deposit: old.deposit,
            })
        });

        Challenges::<T>::translate::<v1::Challenge<T>, _>(|_, _, old| {
            reads += 2;
            writes += 1;
            // An open challenge blocks the removal of its agreement, so the
            // agreement exists.
            let agreement_id = StorageAgreements::<T>::get(old.bucket_id, &old.provider)
                .map(|agreement| agreement.agreement_id)
                .unwrap_or_default();
            Some(Challenge {
                bucket_id: old.bucket_id,
                provider: old.provider,
                challenger: old.challenger,
                agreement_id,
                commitment: old.commitment,
                target: old.target,
                deposit: old.deposit,
                authorized: old.authorized,
                created_at: old.created_at,
            })
        });

        Buckets::<T>::translate::<v1::Bucket<T>, _>(|bucket_id, old| {
            reads += 1;
            writes += 1;
            Some(Bucket {
                members: old.members,
                next_agreement_id: AgreementId(
                    next_ids.get(&bucket_id).copied().unwrap_or_default(),
                ),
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

        T::DbWeight::get().reads_writes(reads, writes)
    }

    #[cfg(feature = "try-runtime")]
    fn pre_upgrade() -> Result<Vec<u8>, sp_runtime::TryRuntimeError> {
        let counts = (
            Buckets::<T>::iter_keys().count() as u64,
            StorageAgreements::<T>::iter_keys().count() as u64,
            Challenges::<T>::iter_keys().count() as u64,
        );
        Ok(counts.encode())
    }

    #[cfg(feature = "try-runtime")]
    fn post_upgrade(state: Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
        let counts: (u64, u64, u64) =
            Decode::decode(&mut &state[..]).map_err(|_| "pre_upgrade state does not decode")?;
        ensure!(
            counts
                == (
                    Buckets::<T>::iter_values().count() as u64,
                    StorageAgreements::<T>::iter_values().count() as u64,
                    Challenges::<T>::iter_values().count() as u64,
                ),
            "a bucket, agreement or challenge does not decode after the migration"
        );
        Ok(())
    }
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
