// SPDX-License-Identifier: Apache-2.0

//! Migrates storage version 1, written by release v0.5.3-paseo (spec 5003),
//! to version 2, which ends two-step provider deregistration.
//!
//! - `ProviderInfo.deregister_at` is dropped. A provider that announced
//!   deregistration keeps `accepting_primary` and `accepting_extensions` as
//!   they are, so it does not accept agreements it has not agreed to again.
//! - The `PendingChallenges` map moves into `ProviderInfo.pending_challenges`
//!   and the map is cleared. `PendingChallengesByBucket` is unchanged.

use crate::{
    BalanceOf, BlockNumberFor, Config, Pallet, ProviderInfo, ProviderSettings, ProviderStats,
    Providers, TicketOf,
};
#[cfg(feature = "try-runtime")]
use alloc::vec::Vec;
use core::marker::PhantomData;
use frame_support::{
    migrations::VersionedMigration, pallet_prelude::*, traits::UncheckedOnRuntimeUpgrade,
};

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

        T::DbWeight::get().reads_writes(
            providers
                .saturating_mul(2)
                .saturating_add(u64::from(cleared.loops)),
            providers.saturating_add(u64::from(cleared.unique)),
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
        Ok(pending.encode())
    }

    #[cfg(feature = "try-runtime")]
    fn post_upgrade(state: Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
        let pending: Vec<(T::AccountId, u32)> =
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
