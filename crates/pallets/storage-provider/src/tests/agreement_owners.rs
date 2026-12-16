// SPDX-License-Identifier: Apache-2.0

//! `AgreementOwners` counts the agreements an account owns on a bucket, so
//! the challenger tier is one point read.

use super::*;

const PRIMARY: u64 = 2;
const REPLICA: u64 = 3;
const OWNER: u64 = 1;
const NEW_OWNER: u64 = 4;

fn replica_terms() -> storage_primitives::ReplicaTerms<u64, u64> {
    storage_primitives::ReplicaTerms {
        sync_balance: 100,
        min_sync_interval: 10,
        sync_price: 10,
    }
}

fn open_primary_and_replica() -> u64 {
    priced_provider(PRIMARY, 200);
    replica_provider(REPLICA, 200);
    let bucket_id = setup_agreement(PRIMARY, OWNER, 20, 100);
    setup_replica_agreement(REPLICA, OWNER, bucket_id, 20, 100, replica_terms());
    bucket_id
}

#[test]
fn counts_every_agreement_the_owner_has_on_the_bucket() {
    new_test_ext().execute_with(|| {
        priced_provider(PRIMARY, 200);
        let bucket_id = setup_agreement(PRIMARY, OWNER, 20, 100);
        assert_eq!(AgreementOwners::<Test>::get(bucket_id, OWNER), 1);

        replica_provider(REPLICA, 200);
        setup_replica_agreement(REPLICA, OWNER, bucket_id, 20, 100, replica_terms());
        assert_eq!(AgreementOwners::<Test>::get(bucket_id, OWNER), 2);
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn ending_an_agreement_lowers_the_count_and_removes_it_at_zero() {
    new_test_ext().execute_with(|| {
        let bucket_id = open_primary_and_replica();
        let expires_at = StorageAgreements::<Test>::get(bucket_id, REPLICA)
            .unwrap()
            .expires_at;
        run_to_block(expires_at + 1);

        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(OWNER),
            bucket_id,
            PRIMARY,
            storage_primitives::EndAction::Pay,
        ));
        assert_eq!(AgreementOwners::<Test>::get(bucket_id, OWNER), 1);

        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(OWNER),
            bucket_id,
            REPLICA,
            storage_primitives::EndAction::Pay,
        ));
        assert!(!AgreementOwners::<Test>::contains_key(bucket_id, OWNER));
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn transfer_moves_the_count_to_the_new_owner() {
    new_test_ext().execute_with(|| {
        let bucket_id = open_primary_and_replica();

        assert_ok!(StorageProvider::transfer_agreement_ownership(
            RuntimeOrigin::signed(OWNER),
            bucket_id,
            REPLICA,
            NEW_OWNER,
        ));
        assert_eq!(AgreementOwners::<Test>::get(bucket_id, OWNER), 1);
        assert_eq!(AgreementOwners::<Test>::get(bucket_id, NEW_OWNER), 1);

        // A primary agreement goes to a bucket admin only.
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(OWNER),
            bucket_id,
            NEW_OWNER,
            Role::Admin,
        ));
        assert_ok!(StorageProvider::transfer_agreement_ownership(
            RuntimeOrigin::signed(OWNER),
            bucket_id,
            PRIMARY,
            NEW_OWNER,
        ));
        assert!(!AgreementOwners::<Test>::contains_key(bucket_id, OWNER));
        assert_eq!(AgreementOwners::<Test>::get(bucket_id, NEW_OWNER), 2);
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn the_challenger_tier_reads_the_index_and_does_not_scan_agreements() {
    new_test_ext().execute_with(|| {
        let bucket_id = open_primary_and_replica();
        assert!(StorageProvider::is_authorized(&OWNER, bucket_id));
        assert!(!StorageProvider::is_authorized(&NEW_OWNER, bucket_id));

        AgreementOwners::<Test>::insert(bucket_id, NEW_OWNER, 1);
        assert!(StorageProvider::is_authorized(&NEW_OWNER, bucket_id));

        AgreementOwners::<Test>::remove(bucket_id, OWNER);
        BucketMembers::<Test>::remove(bucket_id, OWNER);
        assert!(!StorageProvider::is_authorized(&OWNER, bucket_id));
    });
}

#[test]
fn try_state_detects_an_index_that_differs_from_the_agreements() {
    new_test_ext().execute_with(|| {
        let bucket_id = open_primary_and_replica();
        assert_ok!(StorageProvider::do_try_state());

        AgreementOwners::<Test>::insert(bucket_id, OWNER, 1);
        assert!(StorageProvider::do_try_state().is_err());

        AgreementOwners::<Test>::insert(bucket_id, OWNER, 2);
        AgreementOwners::<Test>::insert(bucket_id, NEW_OWNER, 1);
        assert!(StorageProvider::do_try_state().is_err());

        AgreementOwners::<Test>::remove(bucket_id, NEW_OWNER);
        AgreementOwners::<Test>::remove(bucket_id, OWNER);
        assert!(StorageProvider::do_try_state().is_err());
    });
}
