// SPDX-License-Identifier: Apache-2.0

//! Migrates storage version 2 to version 3, which adds `amount_burned` to
//! the provider statistics.
//!
//! Every provider gets `stats.amount_burned = 0`. Version 2 did not record
//! burned amounts.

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
use sp_runtime::traits::Zero;

/// The version 2 layouts of the values that version 3 changes.
pub(crate) mod v2 {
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

    #[derive(Encode, Decode)]
    pub struct ProviderStats<T: Config> {
        pub registered_at: BlockNumberFor<T>,
        pub agreements_total: u32,
        pub agreements_extended: u32,
        pub agreements_not_extended: u32,
        pub agreements_burned: u32,
        pub total_bytes_committed: u64,
        pub challenges_received_authorized: u32,
        pub challenges_received_public: u32,
        pub challenges_failed: u32,
        pub lifetime_revenue: BalanceOf<T>,
    }
}

/// The version 2 to 3 migration, without the storage version check. Use
/// [`MigrateV2ToV3`].
pub struct InnerMigrateV2ToV3<T>(PhantomData<T>);

impl<T: Config> UncheckedOnRuntimeUpgrade for InnerMigrateV2ToV3<T> {
    fn on_runtime_upgrade() -> Weight {
        let mut providers: u64 = 0;

        Providers::<T>::translate::<v2::ProviderInfo<T>, _>(|_, old| {
            providers += 1;
            Some(ProviderInfo {
                multiaddr: old.multiaddr,
                public_key: old.public_key,
                stake: old.stake,
                committed_bytes: old.committed_bytes,
                settings: old.settings,
                stats: ProviderStats {
                    registered_at: old.stats.registered_at,
                    agreements_total: old.stats.agreements_total,
                    agreements_extended: old.stats.agreements_extended,
                    agreements_not_extended: old.stats.agreements_not_extended,
                    agreements_burned: old.stats.agreements_burned,
                    amount_burned: Zero::zero(),
                    total_bytes_committed: old.stats.total_bytes_committed,
                    challenges_received_authorized: old.stats.challenges_received_authorized,
                    challenges_received_public: old.stats.challenges_received_public,
                    challenges_failed: old.stats.challenges_failed,
                    lifetime_revenue: old.stats.lifetime_revenue,
                },
                deregister_at: old.deregister_at,
                deposit: old.deposit,
            })
        });

        T::DbWeight::get().reads_writes(providers, providers)
    }

    #[cfg(feature = "try-runtime")]
    fn pre_upgrade() -> Result<Vec<u8>, sp_runtime::TryRuntimeError> {
        Ok((Providers::<T>::iter_keys().count() as u64).encode())
    }

    #[cfg(feature = "try-runtime")]
    fn post_upgrade(state: Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
        let providers: u64 =
            Decode::decode(&mut &state[..]).map_err(|_| "pre_upgrade state does not decode")?;
        ensure!(
            providers == Providers::<T>::iter_values().count() as u64,
            "a provider does not decode after the migration"
        );
        Ok(())
    }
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
