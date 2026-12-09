// SPDX-License-Identifier: Apache-2.0

//! Migrates storage version 1 to version 2, which adds `kind` to
//! [`Challenge`].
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
    BalanceOf, BlockNumberFor, Challenge, ChallengeKind, Challenges, Config, Pallet, ProviderRole,
    StorageAgreements,
};
#[cfg(feature = "try-runtime")]
use alloc::vec::Vec;
use core::marker::PhantomData;
use frame_support::{
    migrations::VersionedMigration, pallet_prelude::*, traits::UncheckedOnRuntimeUpgrade,
};
use storage_primitives::{BucketId, ChunkLocation, Commitment};

/// Types of storage version 1 that version 2 changed.
pub(crate) mod v1 {
    use super::*;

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
}

/// The version 1 to 2 migration, without the storage version check. Use
/// [`MigrateV1ToV2`].
pub struct InnerMigrateV1ToV2<T>(PhantomData<T>);

impl<T: Config> UncheckedOnRuntimeUpgrade for InnerMigrateV1ToV2<T> {
    fn on_runtime_upgrade() -> Weight {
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

        // Each challenge costs two reads (the challenge and its agreement)
        // and one write.
        T::DbWeight::get().reads_writes(challenges.saturating_mul(2), challenges)
    }

    #[cfg(feature = "try-runtime")]
    fn pre_upgrade() -> Result<Vec<u8>, sp_runtime::TryRuntimeError> {
        let challenges = Challenges::<T>::iter_keys().count() as u64;
        Ok(challenges.encode())
    }

    #[cfg(feature = "try-runtime")]
    fn post_upgrade(state: Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
        let challenges: u64 =
            Decode::decode(&mut &state[..]).map_err(|_| "pre_upgrade state does not decode")?;
        ensure!(
            Challenges::<T>::iter_values().count() as u64 == challenges,
            "a Challenges entry does not decode"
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
