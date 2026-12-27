// SPDX-License-Identifier: Apache-2.0

use super::*;

#[test]
fn member_buckets_index_on_create() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);
        create_bucket(1, 1);

        let member_buckets = MemberBuckets::<Test>::get(1);
        assert_eq!(member_buckets.to_vec(), vec![0, 1]);
    });
}

#[test]
fn member_buckets_index_on_set_member() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);

        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            2,
            Role::Writer
        ));

        let member_buckets = MemberBuckets::<Test>::get(2);
        assert_eq!(member_buckets.to_vec(), vec![0]);

        // Changing the role of an existing member does not add a second entry.
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            2,
            Role::Reader
        ));

        let member_buckets = MemberBuckets::<Test>::get(2);
        assert_eq!(member_buckets.to_vec(), vec![0]);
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

        assert_ok!(StorageProvider::remove_member(
            RuntimeOrigin::signed(1),
            0,
            2
        ));

        // The member deposit paid for this entry. After its release no deposit
        // pays for an empty vector, so the key must not exist.
        assert!(!MemberBuckets::<Test>::contains_key(2));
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

        // Deleting the bucket removes it from every member's index. No deposit
        // pays for an empty entry, so the keys must not exist.
        assert!(!MemberBuckets::<Test>::contains_key(1));
        assert!(!MemberBuckets::<Test>::contains_key(2));
        assert!(!MemberBuckets::<Test>::contains_key(3));
    });
}

#[test]
fn member_buckets_multi_membership() {
    new_test_ext().execute_with(|| {
        // Create 3 buckets owned by different accounts
        create_bucket(1, 1);
        create_bucket(2, 1);
        create_bucket(3, 1);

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

        let member_buckets = MemberBuckets::<Test>::get(4);
        assert_eq!(member_buckets.to_vec(), vec![0, 1, 2]);

        assert_ok!(StorageProvider::remove_member(
            RuntimeOrigin::signed(2),
            1,
            4
        ));

        let member_buckets = MemberBuckets::<Test>::get(4);
        assert_eq!(member_buckets.to_vec(), vec![0, 2]);
    });
}
