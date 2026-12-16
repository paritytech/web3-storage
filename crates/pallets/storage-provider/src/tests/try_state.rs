// SPDX-License-Identifier: Apache-2.0

//! `try_state` invariant checks exercised against real post-extrinsic state:
//! each implemented invariant holds on state the pallet's own extrinsics
//! produce, and a deliberate corruption of each is detected.

use super::*;

/// Every implemented invariant (P0 timing, P1.1 committed_bytes,
/// P1.3 primary_providers and the snapshot signer bitfield, P1.4 MemberBuckets)
/// holds on state produced by the pallet's own extrinsics.
#[test]
fn try_state_holds_on_real_state() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket = setup_agreement(2, 1, 100, 100);
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket,
            3,
            Role::Reader
        ));

        assert_ok!(StorageProvider::do_try_state());
    });
}

/// P0: an invalid config is caught.
#[test]
fn try_state_detects_config_violation() {
    new_test_ext().execute_with(|| {
        assert_ok!(StorageProvider::do_try_state());
        SettlementTimeout::set(0);
        assert!(StorageProvider::do_try_state().is_err());
    });
}

/// P1.1: a `committed_bytes` that no longer matches the sum of agreement
/// `max_bytes` is caught.
#[test]
fn try_state_detects_committed_bytes_mismatch() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        setup_agreement(2, 1, 100, 100);
        assert_ok!(StorageProvider::do_try_state());

        Providers::<Test>::mutate(2, |p| {
            p.as_mut().unwrap().committed_bytes += 1;
        });
        assert!(StorageProvider::do_try_state().is_err());
    });
}

/// P1.3: a `primary_providers` entry without a matching Primary agreement is caught.
#[test]
fn try_state_detects_primary_providers_mismatch() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket = setup_agreement(2, 1, 100, 100);
        assert_ok!(StorageProvider::do_try_state());

        // Drop the agreement while leaving provider 2 in `primary_providers`.
        StorageAgreements::<Test>::remove(bucket, 2);
        assert!(StorageProvider::do_try_state().is_err());
    });
}

/// P1.3: a snapshot signer bitfield shorter than `primary_providers` is caught.
#[test]
fn try_state_detects_signer_bitfield_length_mismatch() {
    new_test_ext().execute_with(|| {
        let bucket = super::challenge::setup_with_snapshot(2, 1);
        assert_ok!(StorageProvider::do_try_state());

        Buckets::<Test>::mutate(bucket, |b| {
            b.as_mut()
                .unwrap()
                .snapshot
                .as_mut()
                .unwrap()
                .primary_signers = Default::default();
        });
        assert!(StorageProvider::do_try_state().is_err());
    });
}

/// P1.4: a bucket member missing from the `MemberBuckets` reverse index is caught.
#[test]
fn try_state_detects_member_index_gap() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);
        assert_ok!(StorageProvider::do_try_state());

        // Admin 1 is still a member of bucket 0 but no longer indexed.
        MemberBuckets::<Test>::remove(1);
        assert!(StorageProvider::do_try_state().is_err());
    });
}

/// `member_count` and `admin_count` equal the `BucketMembers` entries; a
/// drifted counter, a zero admin count and a missing entry are all caught.
#[test]
fn try_state_detects_member_counter_corruption() {
    new_test_ext().execute_with(|| {
        let bucket = create_bucket(1, 1);
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket,
            3,
            Role::Reader
        ));
        assert_ok!(StorageProvider::do_try_state());

        Buckets::<Test>::mutate(bucket, |b| b.as_mut().unwrap().member_count += 1);
        assert!(StorageProvider::do_try_state().is_err());
        Buckets::<Test>::mutate(bucket, |b| b.as_mut().unwrap().member_count -= 1);
        assert_ok!(StorageProvider::do_try_state());

        Buckets::<Test>::mutate(bucket, |b| b.as_mut().unwrap().admin_count += 1);
        assert!(StorageProvider::do_try_state().is_err());
        Buckets::<Test>::mutate(bucket, |b| b.as_mut().unwrap().admin_count -= 1);
        assert_ok!(StorageProvider::do_try_state());

        Buckets::<Test>::mutate(bucket, |b| b.as_mut().unwrap().admin_count = 0);
        assert!(StorageProvider::do_try_state().is_err());
    });
}

/// A `BucketMembers` entry removed behind the pallet's back is caught.
#[test]
fn try_state_detects_removed_member_entry() {
    new_test_ext().execute_with(|| {
        let bucket = create_bucket(1, 1);
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket,
            3,
            Role::Reader
        ));
        assert_ok!(StorageProvider::do_try_state());

        BucketMembers::<Test>::remove(bucket, 3);
        assert!(StorageProvider::do_try_state().is_err());
    });
}

/// A `BucketMembers` entry of a bucket that does not exist is caught.
#[test]
fn try_state_detects_member_entry_without_bucket() {
    new_test_ext().execute_with(|| {
        let bucket = create_bucket(1, 1);
        assert_ok!(StorageProvider::do_try_state());

        Buckets::<Test>::remove(bucket);
        assert!(StorageProvider::do_try_state().is_err());
    });
}

/// Storage-deposit holds equal the recorded tickets; a hold released behind
/// the pallet's back is caught.
#[test]
fn try_state_detects_storage_deposit_hold_mismatch() {
    use frame_support::traits::{fungible::MutateHold, tokens::Precision};

    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket = setup_agreement(2, 1, 100, 100);
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket,
            3,
            Role::Reader
        ));
        assert_ok!(StorageProvider::do_try_state());

        assert_ok!(Balances::release(
            &HoldReason::StorageDeposit.into(),
            &1,
            10,
            Precision::Exact
        ));
        assert!(StorageProvider::do_try_state().is_err());
    });
}

/// A `StorageDeposit` hold on an account with no record behind it is a
/// ticket that was dropped from state without being released; it is caught
/// even though no record points at the account.
#[test]
fn try_state_detects_a_storage_deposit_hold_without_a_record() {
    use frame_support::traits::fungible::MutateHold;

    new_test_ext().execute_with(|| {
        create_bucket(1, 1);
        assert_ok!(StorageProvider::do_try_state());

        assert_ok!(Balances::hold(&HoldReason::StorageDeposit.into(), &5, 10));
        assert!(StorageProvider::do_try_state().is_err());
    });
}

/// A reverse-index entry left at zero is caught.
#[test]
fn try_state_detects_leftover_empty_entries() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);
        assert_ok!(StorageProvider::do_try_state());

        PendingChallengesByBucket::<Test>::insert(0, 2, 0);
        assert!(StorageProvider::do_try_state().is_err());
        PendingChallengesByBucket::<Test>::remove(0, 2);

        MemberBuckets::<Test>::insert(5, frame_support::BoundedVec::default());
        assert!(StorageProvider::do_try_state().is_err());
    });
}
/// An `AgreementNonces` entry is legitimate while its owner exists, and is
/// gone once the owner is reaped. An entry left behind for a missing account
/// (a runtime without the `OnKilledAccount` hook) is caught.
#[test]
fn try_state_detects_agreement_nonce_of_missing_account() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 100, 100);
        assert_eq!(AgreementNonces::<Test>::get(1), 1);
        assert_ok!(StorageProvider::do_try_state());

        // Reaping the owner removes the entry, so the invariant still holds.
        release_owner_records(1, bucket_id, 2);
        reap(1);
        assert!(!AgreementNonces::<Test>::contains_key(1));
        assert_ok!(StorageProvider::do_try_state());

        // An entry for an account that does not exist is caught.
        AgreementNonces::<Test>::insert(1, 1);
        assert!(StorageProvider::do_try_state().is_err());
    });
}

/// A provider's `pending_challenges` must equal the number of challenges
/// naming it.
#[test]
fn try_state_detects_pending_challenges_mismatch() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        assert_ok!(StorageProvider::do_try_state());

        Providers::<Test>::mutate(2, |p| p.as_mut().unwrap().pending_challenges = 1);
        assert!(StorageProvider::do_try_state().is_err());
    });
}

/// `ProviderChallenges` and `ChallengerChallenges` must hold exactly one
/// entry per challenge.
#[test]
fn try_state_detects_challenge_index_mismatch() {
    new_test_ext().execute_with(|| {
        let bucket_id = super::challenge::setup_with_snapshot(2, 1);
        assert_ok!(StorageProvider::challenge_checkpoint(
            RuntimeOrigin::signed(3),
            bucket_id,
            2,
            storage_primitives::ChunkLocation {
                leaf_index: 0,
                chunk_index: 0,
            },
        ));
        assert_ok!(StorageProvider::do_try_state());
        let (deadline, index, _) = Challenges::<Test>::iter().next().unwrap();
        let id = ChallengeId { deadline, index };

        ProviderChallenges::<Test>::remove(2, id);
        assert!(StorageProvider::do_try_state().is_err());
        ProviderChallenges::<Test>::insert(2, id, ());
        assert_ok!(StorageProvider::do_try_state());

        ChallengerChallenges::<Test>::remove(3, id);
        assert!(StorageProvider::do_try_state().is_err());
        ChallengerChallenges::<Test>::insert(3, id, ());
        assert_ok!(StorageProvider::do_try_state());

        ProviderChallenges::<Test>::insert(
            2,
            ChallengeId {
                deadline,
                index: index + 1,
            },
            (),
        );
        assert!(StorageProvider::do_try_state().is_err());
    });
}
