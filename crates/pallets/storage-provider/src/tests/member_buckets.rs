// SPDX-License-Identifier: Apache-2.0

use super::*;

/// The bucket ids `account` has a `MemberBuckets` key for, in ascending order.
fn indexed(account: u64) -> Vec<u64> {
    let mut ids: Vec<u64> = pallet::MemberBuckets::<Test>::iter_key_prefix(account).collect();
    ids.sort();
    ids
}

#[test]
fn member_buckets_index_on_create() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);
        create_bucket(1, 1);

        assert_eq!(indexed(1), vec![0, 1]);
    });
}

#[test]
fn member_buckets_index_on_set_member() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);

        // Add account 2 as writer
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            2,
            Role::Writer
        ));

        assert_eq!(indexed(2), vec![0]);

        // Updating role (not a new member) should not duplicate entry
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            2,
            Role::Reader
        ));

        assert_eq!(indexed(2), vec![0]);
    });
}

#[test]
fn member_buckets_index_on_remove_member() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            2,
            Role::Writer
        ));

        // Remove account 2
        assert_ok!(StorageProvider::remove_member(
            RuntimeOrigin::signed(1),
            0,
            2
        ));

        // The member deposit paid for this key; once released, the key must
        // be gone.
        assert!(!pallet::MemberBuckets::<Test>::contains_key(2, 0));
    });
}

#[test]
fn member_buckets_index_on_bucket_delete() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            2,
            Role::Writer
        ));
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            3,
            Role::Reader
        ));

        assert_ok!(StorageProvider::remove_member(
            RuntimeOrigin::signed(1),
            0,
            2
        ));
        assert_ok!(StorageProvider::remove_member(
            RuntimeOrigin::signed(1),
            0,
            3
        ));
        assert_ok!(StorageProvider::delete_bucket(RuntimeOrigin::signed(1), 0));

        // Every member's key for the deleted bucket must be gone.
        assert!(!pallet::MemberBuckets::<Test>::contains_key(1, 0));
        assert!(!pallet::MemberBuckets::<Test>::contains_key(2, 0));
        assert!(!pallet::MemberBuckets::<Test>::contains_key(3, 0));
    });
}

#[test]
fn member_buckets_multi_membership() {
    new_test_ext().execute_with(|| {
        // Create 3 buckets owned by different accounts
        create_bucket(1, 1);
        create_bucket(2, 1);
        create_bucket(3, 1);

        // Add account 4 to all 3 buckets
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            4,
            Role::Writer
        ));
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(2),
            1,
            4,
            Role::Reader
        ));
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(3),
            2,
            4,
            Role::Admin
        ));

        assert_eq!(indexed(4), vec![0, 1, 2]);

        // Remove from bucket 1 only
        assert_ok!(StorageProvider::remove_member(
            RuntimeOrigin::signed(2),
            1,
            4
        ));

        assert_eq!(indexed(4), vec![0, 2]);
    });
}
