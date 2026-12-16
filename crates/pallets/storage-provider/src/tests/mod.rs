// SPDX-License-Identifier: Apache-2.0

//! Tests for the storage provider pallet.

use crate::{mock::*, *};
use bitvec::prelude::Lsb0;
use frame_support::{assert_err, assert_noop, assert_ok};
use storage_primitives::{BucketTarget, Role};

/// Helper function to create a test public key (32 bytes).
fn test_public_key() -> frame_support::BoundedVec<u8, frame_support::traits::ConstU32<64>> {
    vec![1u8; 32].try_into().unwrap()
}

/// Open challenges recorded on the provider, 0 when it has no record.
fn pending_challenges(provider: u64) -> u32 {
    Providers::<Test>::get(provider).map_or(0, |p| p.pending_challenges)
}

/// Replica terms used by tests that only need some valid value.
fn replica_params() -> storage_primitives::ReplicaTerms<u64, u64> {
    storage_primitives::ReplicaTerms {
        sync_balance: 100,
        min_sync_interval: 10,
        sync_price: 10,
    }
}

/// Position of the first pallet event matching `pred` in this block's event
/// list.
fn event_position(pred: impl Fn(&Event<Test>) -> bool) -> usize {
    System::events()
        .iter()
        .position(|record| matches!(&record.event, RuntimeEvent::StorageProvider(e) if pred(e)))
        .expect("event emitted")
}

/// What this pallet is holding from `who` under one reason.
fn held(reason: HoldReason, who: u64) -> u64 {
    use frame_support::traits::fungible::InspectHold;
    Balances::balance_on_hold(&reason.into(), &who)
}

/// An account with storage deposits on hold cannot be reaped: settle the
/// owner's primary agreement at its expiry and delete the bucket first, which
/// releases every deposit the owner holds for that bucket.
fn release_owner_records(owner: u64, bucket_id: u64, provider: u64) {
    let agreement = StorageAgreements::<Test>::get(bucket_id, provider).unwrap();
    run_to_block(agreement.expires_at);
    assert_ok!(StorageProvider::end_agreement(
        RuntimeOrigin::signed(owner),
        bucket_id,
        provider,
        storage_primitives::EndAction::Pay,
    ));
    assert_ok!(StorageProvider::delete_bucket(
        RuntimeOrigin::signed(owner),
        bucket_id
    ));
}

/// An agreement deposit ticket held on `owner`, for tests that write
/// agreements into storage directly.
fn agreement_deposit(owner: u64) -> TicketOf<Test> {
    use frame_support::traits::Consideration;
    <Test as Config>::StorageDeposit::new(&owner, StorageProvider::agreement_footprint()).unwrap()
}

/// A provider that actually charges, so agreements escrow a non-zero amount.
/// The default mock settings price at zero, which would make hold assertions
/// trivially true.
fn priced_provider(who: u64, stake: u64) {
    register_provider_with_settings(
        who,
        stake,
        ProviderSettings {
            price_per_byte: 1,
            accepting_primary: true,
            ..Default::default()
        },
    );
}

/// Wipe a provider's stake the way a failed challenge does: slash the held
/// collateral into the treasury and zero the bookkeeping. Goes through the same
/// helper production uses, so the `Holds` ledger stays consistent with
/// `ProviderInfo::stake`.
fn slash_provider_stake(provider: u64) {
    Providers::<Test>::mutate(provider, |maybe_provider| {
        if let Some(info) = maybe_provider {
            let slashed = StorageProvider::slash_stake_to_treasury(&provider, info.stake);
            assert_eq!(slashed, info.stake, "entire stake should have been slashed");
            info.stake = 0;
        }
    });
}

/// Register a provider that also takes replica agreements at a fixed sync price.
fn replica_provider(who: u64, stake: u64) {
    register_provider_with_settings(
        who,
        stake,
        ProviderSettings {
            price_per_byte: 1,
            accepting_primary: true,
            replica_sync_price: Some(10),
            ..Default::default()
        },
    );
}

mod agreement;
mod agreement_owners;
mod auto_matching;
mod bucket;
mod challenge;
mod checkpoint;
mod deposits;
mod end_agreement;
mod error_paths;
mod extend_topup;
mod genesis;
mod holds;
mod member_buckets;
mod migration_v2;
mod misc;
mod primary_provider;
mod provider;
mod replica;
mod runtime_api;
mod signatures;
mod transfer;
mod try_state;
mod visibility;
