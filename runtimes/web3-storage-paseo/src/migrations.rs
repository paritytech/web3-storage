// SPDX-License-Identifier: GPL-3.0-only

//! Single-block storage migrations for the Paseo Web3 Storage runtime.
//!
//! Wired into the runtime via `frame_system::Config::SingleBlockMigrations`.
//! Each entry is gated on an on-chain storage version or clears a storage
//! prefix that stays empty afterwards, so the tuple is safe to leave in place
//! across releases.

use crate::{Runtime, StorageProvider};
use frame_support::{
    migrations::RemoveStorage,
    parameter_types,
    storage::unhashed,
    traits::{GetStorageVersion, OnRuntimeUpgrade, PalletInfoAccess},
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

/// Removes the `:MinStakePerByte:` parameter override key.
///
/// The runtime no longer has this parameter, so a value stored under its key has no effect.
/// It only reads and writes the key, so it is safe to leave in [`Migrations`] across releases.
pub struct RemoveMinStakePerByteKey;

impl RemoveMinStakePerByteKey {
    pub fn key() -> [u8; 16] {
        Twox128::hash(b":MinStakePerByte:")
    }
}

impl OnRuntimeUpgrade for RemoveMinStakePerByteKey {
    fn on_runtime_upgrade() -> Weight {
        unhashed::kill(&Self::key());
        <Runtime as frame_system::Config>::DbWeight::get().writes(1)
    }
}

parameter_types! {
    pub StorageProviderName: &'static str = <StorageProvider as PalletInfoAccess>::name();
    pub const PendingChallengesByBucketName: &'static str = "PendingChallengesByBucket";
}

/// Clears the entries of the `PendingChallengesByBucket` map, which the
/// pallet no longer has.
pub type RemovePendingChallengesByBucket = RemoveStorage<
    StorageProviderName,
    PendingChallengesByBucketName,
    <Runtime as frame_system::Config>::DbWeight,
>;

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
    RemovePendingChallengesByBucket,
    RemoveMinStakePerByteKey,
);
