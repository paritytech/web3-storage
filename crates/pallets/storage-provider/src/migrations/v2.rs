// SPDX-License-Identifier: Apache-2.0

//! Migrates storage version 1, written by release v0.5.3-paseo (spec 5003),
//! to version 2, which ends two-step provider deregistration, adds `kind`
//! to [`Challenge`] and adds the [`ProviderBuckets`] index.
//!
//! - `ProviderInfo.deregister_at` is dropped. A provider that announced
//!   deregistration keeps `accepting_primary` and `accepting_extensions` as
//!   they are, so it does not accept agreements it has not agreed to again.
//! - The `PendingChallenges` map moves into `ProviderInfo.pending_challenges`
//!   and the map is cleared. `PendingChallengesByBucket` is unchanged.
//! - Every open challenge gets a [`ChallengeKind`].
//! - [`ProviderBuckets`] gets one entry for each [`StorageAgreements`] entry.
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

use crate::{
    BalanceOf, BlockNumberFor, Challenge, ChallengeKind, Challenges, Config, Pallet,
    ProviderBuckets, ProviderInfo, ProviderRole, ProviderSettings, ProviderStats, Providers,
    StorageAgreements, TicketOf,
};
#[cfg(feature = "try-runtime")]
use alloc::vec::Vec;
use core::marker::PhantomData;
use frame_support::{
    migrations::VersionedMigration, pallet_prelude::*, traits::UncheckedOnRuntimeUpgrade,
};
use storage_primitives::{BucketId, ChunkLocation, Commitment};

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

        let mut agreements: u64 = 0;
        for (bucket_id, provider) in StorageAgreements::<T>::iter_keys() {
            agreements += 1;
            ProviderBuckets::<T>::insert(provider, bucket_id, ());
        }

        // Each provider costs two reads (the provider and its old
        // `PendingChallenges` entry) and one write. Each challenge costs two
        // reads (the challenge and its agreement) and one write. Each agreement
        // costs one read and one write.
        T::DbWeight::get().reads_writes(
            providers
                .saturating_mul(2)
                .saturating_add(u64::from(cleared.loops))
                .saturating_add(challenges.saturating_mul(2))
                .saturating_add(agreements),
            providers
                .saturating_add(u64::from(cleared.unique))
                .saturating_add(challenges)
                .saturating_add(agreements),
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
        let agreements = StorageAgreements::<T>::iter_keys().count() as u64;
        Ok((pending, challenges, agreements).encode())
    }

    #[cfg(feature = "try-runtime")]
    fn post_upgrade(state: Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
        let (pending, challenges, agreements): (Vec<(T::AccountId, u32)>, u64, u64) =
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
            StorageAgreements::<T>::iter_keys().count() as u64 == agreements,
            "the number of agreements changed"
        );
        ensure!(
            ProviderBuckets::<T>::iter_keys().count() as u64 == agreements,
            "ProviderBuckets does not have one entry for each agreement"
        );
        ensure!(
            StorageAgreements::<T>::iter_keys().all(|(bucket_id, provider)| {
                ProviderBuckets::<T>::contains_key(provider, bucket_id)
            }),
            "an agreement has no ProviderBuckets entry"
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
