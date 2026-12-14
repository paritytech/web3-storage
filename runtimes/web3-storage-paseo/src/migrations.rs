// SPDX-License-Identifier: GPL-3.0-only

//! Single-block storage migrations for the Paseo Web3 Storage runtime.
//!
//! Wired into the runtime via `frame_system::Config::SingleBlockMigrations`.
//! Each entry is gated on an on-chain storage version, so the tuple is safe to
//! leave in place across releases.

use crate::{Runtime, StorageProvider};
use frame_support::{
    storage::unhashed,
    traits::{GetStorageVersion, OnRuntimeUpgrade},
    weights::Weight,
    StorageHasher, Twox128,
};

/// Removes the `:DeregisterAnnouncementPeriod:` parameter override key.
///
/// The runtime no longer has this parameter, so a value stored under its key has no effect.
/// Runs only while `StorageProvider` is at storage version 1, so it must come before
/// `MigrateV1ToV2` in [`Migrations`].
pub struct RemoveDeregisterAnnouncementPeriodKey;

impl RemoveDeregisterAnnouncementPeriodKey {
    pub fn key() -> [u8; 16] {
        Twox128::hash(b":DeregisterAnnouncementPeriod:")
    }
}

impl OnRuntimeUpgrade for RemoveDeregisterAnnouncementPeriodKey {
    fn on_runtime_upgrade() -> Weight {
        let db_weight = <Runtime as frame_system::Config>::DbWeight::get();
        if StorageProvider::on_chain_storage_version() != 1 {
            return db_weight.reads(1);
        }
        unhashed::kill(&Self::key());
        db_weight.reads_writes(1, 1)
    }
}

/// Storage migrations run on runtime upgrade, in order.
pub type Migrations = (
    // SDK `polkadot-stable2606` bumped both pallets' in-code storage versions.
    // Each migration is gated on the on-chain version, so both are no-ops once
    // applied.
    cumulus_pallet_parachain_system::migration::v3::Migration<Runtime>,
    cumulus_pallet_xcmp_queue::migration::v7::MigrateV6ToV7<Runtime>,
    cumulus_pallet_parachain_system::migration::MigrateV3ToV4<Runtime>,
    RemoveDeregisterAnnouncementPeriodKey,
    pallet_storage_provider::migrations::v2::MigrateV1ToV2<Runtime>,
    pallet_storage_provider::migrations::v3::MigrateV2ToV3<Runtime>,
);
