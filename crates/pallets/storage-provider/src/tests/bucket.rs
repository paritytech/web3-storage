// SPDX-License-Identifier: Apache-2.0

use super::*;

#[test]
fn create_bucket_works() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 2);

        let bucket = Buckets::<Test>::get(0).unwrap();
        assert_eq!(bucket.min_providers, 2);
        assert_eq!(bucket.member_count, 1);
        assert_eq!(bucket.admin_count, 1);
        assert_eq!(BucketMembers::<Test>::get(0, 1).unwrap().role, Role::Admin);
        assert!(bucket.primary_providers.is_empty());
        assert_eq!(bucket.visibility, storage_primitives::Visibility::Public);
        assert!(bucket.snapshot.is_none());
        assert!(bucket.frozen_start_seq.is_none());
        assert_eq!(bucket.creator, 1);

        // Check bucket ID incremented
        assert_eq!(NextBucketId::<Test>::get(), 1);
    });
}

/// The bucket record and the creator's own member entry stay in state until
/// someone removes them, so the creator pays a deposit for each; without one,
/// buckets would be free to spam.
#[test]
fn create_bucket_holds_a_storage_deposit_on_the_creator() {
    new_test_ext().execute_with(|| {
        let free_before = Balances::free_balance(1);

        create_bucket(1, 1);

        assert_eq!(held(HoldReason::StorageDeposit, 1), 20);
        assert_eq!(Balances::free_balance(1), free_before - 20);
    });
}

/// A member entry is a record the adding admin chose to create, so the admin
/// pays for it: a member must not be charged for someone else's action, and a
/// role change creates no new record.
#[test]
fn set_member_holds_the_deposit_on_the_adding_admin_not_the_member() {
    new_test_ext().execute_with(|| {
        let bucket_id = create_bucket(1, 1);
        let admin_held = held(HoldReason::StorageDeposit, 1);

        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            Role::Writer
        ));
        assert_eq!(held(HoldReason::StorageDeposit, 1), admin_held + 10);
        assert_eq!(held(HoldReason::StorageDeposit, 2), 0);

        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            Role::Reader
        ));
        assert_eq!(held(HoldReason::StorageDeposit, 1), admin_held + 10);

        let member = BucketMembers::<Test>::get(bucket_id, 2).unwrap();
        assert_eq!(member.depositor, 1);
    });
}

/// An admin that cannot fund the deposit cannot create the entry; the hold
/// fails before any state is written.
#[test]
fn set_member_fails_without_funds_for_the_deposit() {
    new_test_ext().execute_with(|| {
        let bucket_id = create_bucket(1, 1);
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket_id,
            9,
            Role::Admin
        ));
        assert_ok!(Balances::force_set_balance(RuntimeOrigin::root(), 9, 5));

        assert_noop!(
            StorageProvider::set_member(RuntimeOrigin::signed(9), bucket_id, 7, Role::Reader),
            sp_runtime::TokenError::FundsUnavailable
        );
    });
}

/// The refund goes to whoever paid, whatever admin performs the removal and
/// whether the removed member is the depositor itself.
#[test]
fn removing_a_member_refunds_the_admin_who_added_them() {
    new_test_ext().execute_with(|| {
        let bucket_id = create_bucket(1, 1);
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            Role::Writer
        ));
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket_id,
            3,
            Role::Admin
        ));
        let depositor_held = held(HoldReason::StorageDeposit, 1);
        let other_admin_free = Balances::free_balance(3);

        assert_ok!(StorageProvider::remove_member(
            RuntimeOrigin::signed(3),
            bucket_id,
            2
        ));
        assert_eq!(held(HoldReason::StorageDeposit, 1), depositor_held - 10);
        assert_eq!(Balances::free_balance(3), other_admin_free);

        assert_ok!(StorageProvider::remove_member(
            RuntimeOrigin::signed(1),
            bucket_id,
            1
        ));
        assert_eq!(held(HoldReason::StorageDeposit, 1), depositor_held - 20);
    });
}

/// The deposit is what makes a bucket cost something, so an account that
/// cannot fund it must not get the record.
#[test]
fn create_bucket_fails_without_funds_for_the_deposit() {
    new_test_ext().execute_with(|| {
        assert_ok!(Balances::force_set_balance(RuntimeOrigin::root(), 9, 5));

        assert_noop!(
            StorageProvider::create_bucket(
                RuntimeOrigin::signed(9),
                1,
                storage_primitives::Visibility::Public
            ),
            sp_runtime::TokenError::FundsUnavailable
        );
    });
}

/// The deposit belongs to whoever created the bucket, not to whoever removes
/// it: a later admin must not receive the creator's funds.
#[test]
fn removing_a_bucket_refunds_the_creator_not_the_admin_who_removes_it() {
    new_test_ext().execute_with(|| {
        let creator_free = Balances::free_balance(1);
        let admin_free = Balances::free_balance(3);
        let bucket_id = create_bucket(1, 1);
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket_id,
            3,
            Role::Admin
        ));
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket_id,
            1,
            Role::Reader
        ));
        assert_ok!(StorageProvider::remove_member(
            RuntimeOrigin::signed(3),
            bucket_id,
            1
        ));

        assert_ok!(StorageProvider::delete_bucket(
            RuntimeOrigin::signed(3),
            bucket_id
        ));

        assert_eq!(held(HoldReason::StorageDeposit, 1), 0);
        assert_eq!(held(HoldReason::StorageDeposit, 3), 0);
        assert_eq!(Balances::free_balance(1), creator_free);
        assert_eq!(Balances::free_balance(3), admin_free);
        assert!(Buckets::<Test>::get(bucket_id).is_none());
    });
}

/// Deleting a bucket is how its deposits come back: the record and the
/// remaining member entry are removed together, and each deposit returns to
/// whoever paid it, whichever admin performs the deletion.
#[test]
fn delete_bucket_refunds_the_creator_and_the_last_member_depositor() {
    new_test_ext().execute_with(|| {
        System::set_block_number(1);
        let creator_free = Balances::free_balance(1);
        let bucket_id = create_bucket(1, 1);
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket_id,
            3,
            Role::Admin
        ));
        let other_admin_free = Balances::free_balance(3);
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(3),
            bucket_id,
            2,
            Role::Reader
        ));
        assert_ok!(StorageProvider::remove_member(
            RuntimeOrigin::signed(3),
            bucket_id,
            2
        ));
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket_id,
            1,
            Role::Reader
        ));
        assert_ok!(StorageProvider::remove_member(
            RuntimeOrigin::signed(3),
            bucket_id,
            1
        ));
        assert_eq!(held(HoldReason::StorageDeposit, 1), 20);

        assert_ok!(StorageProvider::delete_bucket(
            RuntimeOrigin::signed(3),
            bucket_id
        ));

        assert!(Buckets::<Test>::get(bucket_id).is_none());
        assert!(BucketMembers::<Test>::iter_prefix(bucket_id)
            .next()
            .is_none());
        assert_eq!(held(HoldReason::StorageDeposit, 1), 0);
        assert_eq!(held(HoldReason::StorageDeposit, 3), 0);
        assert_eq!(Balances::free_balance(1), creator_free);
        assert_eq!(Balances::free_balance(3), other_admin_free);
        for account in [1, 2, 3] {
            assert!(MemberBuckets::<Test>::iter_key_prefix(account)
                .next()
                .is_none());
        }
        System::assert_last_event(Event::<Test>::BucketDeleted { bucket_id }.into());
        assert_ok!(StorageProvider::do_try_state());
    });
}

/// Deleting needs the caller to be the only member, so no other member is
/// left without its entry and deposit refund.
#[test]
fn delete_bucket_rejects_a_bucket_with_other_members() {
    new_test_ext().execute_with(|| {
        let bucket_id = create_bucket(1, 1);
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            Role::Reader
        ));
        assert_noop!(
            StorageProvider::delete_bucket(RuntimeOrigin::signed(1), bucket_id),
            Error::<Test>::BucketHasMembers
        );

        assert_ok!(StorageProvider::remove_member(
            RuntimeOrigin::signed(1),
            bucket_id,
            2
        ));
        assert_ok!(StorageProvider::delete_bucket(
            RuntimeOrigin::signed(1),
            bucket_id
        ));
    });
}

/// Deleting is an admin power like the other bucket mutations; a writer must
/// not be able to erase the bucket and trigger the refunds.
#[test]
fn delete_bucket_requires_an_admin() {
    new_test_ext().execute_with(|| {
        let bucket_id = create_bucket(1, 1);
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            Role::Writer
        ));

        assert_noop!(
            StorageProvider::delete_bucket(RuntimeOrigin::signed(2), bucket_id),
            Error::<Test>::NotBucketAdmin
        );
        assert_noop!(
            StorageProvider::delete_bucket(RuntimeOrigin::signed(1), 99),
            Error::<Test>::BucketNotFound
        );
    });
}

/// An agreement contains the owner's escrow and the provider's obligations,
/// so `delete_bucket` requires every agreement on the bucket to end first.
#[test]
fn delete_bucket_rejects_a_bucket_with_an_agreement() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 100);

        assert_noop!(
            StorageProvider::delete_bucket(RuntimeOrigin::signed(1), bucket_id),
            Error::<Test>::BucketNotEmpty
        );

        run_to_block(101);
        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            storage_primitives::EndAction::Pay,
        ));
        assert_ok!(StorageProvider::delete_bucket(
            RuntimeOrigin::signed(1),
            bucket_id
        ));
        assert_eq!(held(HoldReason::StorageDeposit, 1), 0);
    });
}

#[test]
fn create_multiple_buckets_increments_id() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);
        create_bucket(2, 2);
        create_bucket(1, 3);

        assert_eq!(NextBucketId::<Test>::get(), 3);
        assert!(Buckets::<Test>::get(0).is_some());
        assert!(Buckets::<Test>::get(1).is_some());
        assert!(Buckets::<Test>::get(2).is_some());
    });
}

#[test]
fn set_member_works() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);

        // Add writer
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            2,
            Role::Writer
        ));

        let bucket = Buckets::<Test>::get(0).unwrap();
        assert_eq!(bucket.member_count, 2);
        assert_eq!(bucket.admin_count, 1);

        let writer = BucketMembers::<Test>::get(0, 2).unwrap();
        assert_eq!(writer.role, Role::Writer);
    });
}

#[test]
fn set_member_updates_existing_role() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);

        // Add as writer
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            2,
            Role::Writer
        ));

        // Promote to admin
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            2,
            Role::Admin
        ));

        let bucket = Buckets::<Test>::get(0).unwrap();
        assert_eq!(bucket.member_count, 2);
        assert_eq!(bucket.admin_count, 2);
        assert_eq!(BucketMembers::<Test>::get(0, 2).unwrap().role, Role::Admin);
    });
}

#[test]
fn set_member_fails_for_non_admin() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);

        // Non-admin tries to add member
        assert_noop!(
            StorageProvider::set_member(RuntimeOrigin::signed(2), 0, 3, Role::Writer),
            Error::<Test>::NotBucketAdmin
        );
    });
}

#[test]
fn cannot_demote_other_admin() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);

        // Add second admin
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            2,
            Role::Admin
        ));

        // Admin 1 tries to demote admin 2
        assert_noop!(
            StorageProvider::set_member(RuntimeOrigin::signed(1), 0, 2, Role::Writer),
            Error::<Test>::CannotDemoteAdmin
        );
    });
}

#[test]
fn last_admin_cannot_self_demote() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);

        // Admin 1 is the sole admin and cannot demote themselves.
        assert_noop!(
            StorageProvider::set_member(RuntimeOrigin::signed(1), 0, 1, Role::Writer),
            Error::<Test>::LastAdminCannotBeRemoved
        );
    });
}

#[test]
fn last_admin_cannot_be_removed() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);

        assert_noop!(
            StorageProvider::remove_member(RuntimeOrigin::signed(1), 0, 1),
            Error::<Test>::LastAdminCannotBeRemoved
        );
    });
}

#[test]
fn admin_can_demote_self() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);

        // Add second admin
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            2,
            Role::Admin
        ));

        // Admin 1 demotes self
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            1,
            Role::Writer
        ));

        let bucket = Buckets::<Test>::get(0).unwrap();
        assert_eq!(bucket.member_count, 2);
        assert_eq!(bucket.admin_count, 1);
        assert_eq!(BucketMembers::<Test>::get(0, 1).unwrap().role, Role::Writer);
    });
}

#[test]
fn remove_member_works() {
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

        let bucket = Buckets::<Test>::get(0).unwrap();
        assert_eq!(bucket.member_count, 1);
        assert_eq!(bucket.admin_count, 1);
        assert!(!BucketMembers::<Test>::contains_key(0, 2));
    });
}

#[test]
fn remove_member_fails_for_non_existent() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);

        assert_noop!(
            StorageProvider::remove_member(RuntimeOrigin::signed(1), 0, 99),
            Error::<Test>::MemberNotFound
        );
    });
}

#[test]
fn set_min_providers_works() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        register_provider(3, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);
        setup_added_primary(3, 1, bucket_id, 50, 200);

        assert_ok!(StorageProvider::set_min_providers(
            RuntimeOrigin::signed(1),
            bucket_id,
            2
        ));

        let bucket = Buckets::<Test>::get(bucket_id).unwrap();
        assert_eq!(bucket.min_providers, 2);
    });
}

#[test]
fn set_min_providers_rejects_zero() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);

        // Zero would let `checkpoint` accept a commitment no provider signed.
        assert_noop!(
            StorageProvider::set_min_providers(RuntimeOrigin::signed(1), bucket_id, 0),
            Error::<Test>::InvalidMinProviders
        );
    });
}

#[test]
fn freeze_bucket_requires_snapshot() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);

        assert_noop!(
            StorageProvider::freeze_bucket(RuntimeOrigin::signed(1), 0),
            Error::<Test>::NoSnapshot
        );
    });
}

#[test]
fn member_counters_follow_every_role_transition() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);
        let counts = || {
            let bucket = Buckets::<Test>::get(0).unwrap();
            (bucket.member_count, bucket.admin_count)
        };
        assert_eq!(counts(), (1, 1));

        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            2,
            Role::Reader
        ));
        assert_eq!(counts(), (2, 1));

        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            2,
            Role::Writer
        ));
        assert_eq!(counts(), (2, 1));

        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            2,
            Role::Admin
        ));
        assert_eq!(counts(), (2, 2));

        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            2,
            Role::Admin
        ));
        assert_eq!(counts(), (2, 2));

        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            3,
            Role::Admin
        ));
        assert_eq!(counts(), (3, 3));

        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            1,
            Role::Reader
        ));
        assert_eq!(counts(), (3, 2));

        assert_ok!(StorageProvider::remove_member(
            RuntimeOrigin::signed(2),
            0,
            2
        ));
        assert_eq!(counts(), (2, 1));

        assert_ok!(StorageProvider::remove_member(
            RuntimeOrigin::signed(3),
            0,
            1
        ));
        assert_eq!(counts(), (1, 1));
        assert!(!BucketMembers::<Test>::contains_key(0, 1));
        assert!(!BucketMembers::<Test>::contains_key(0, 2));
        assert!(BucketMembers::<Test>::contains_key(0, 3));
    });
}

#[test]
fn rejected_member_changes_leave_the_counters_unchanged() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            2,
            Role::Admin
        ));

        assert_noop!(
            StorageProvider::set_member(RuntimeOrigin::signed(1), 0, 2, Role::Reader),
            Error::<Test>::CannotDemoteAdmin
        );
        assert_noop!(
            StorageProvider::remove_member(RuntimeOrigin::signed(1), 0, 2),
            Error::<Test>::CannotDemoteAdmin
        );
        assert_noop!(
            StorageProvider::remove_member(RuntimeOrigin::signed(1), 0, 9),
            Error::<Test>::MemberNotFound
        );

        let bucket = Buckets::<Test>::get(0).unwrap();
        assert_eq!((bucket.member_count, bucket.admin_count), (2, 2));
    });
}

#[test]
fn set_member_at_the_member_cap_fails_and_changing_a_role_still_works() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);
        for i in 2..=100 {
            assert_ok!(StorageProvider::set_member(
                RuntimeOrigin::signed(1),
                0,
                i,
                Role::Reader
            ));
        }
        assert_eq!(Buckets::<Test>::get(0).unwrap().member_count, 100);

        assert_noop!(
            StorageProvider::set_member(RuntimeOrigin::signed(1), 0, 101, Role::Reader),
            Error::<Test>::TooManyMembers
        );
        assert!(!BucketMembers::<Test>::contains_key(0, 101));

        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            50,
            Role::Writer
        ));
        assert_eq!(Buckets::<Test>::get(0).unwrap().member_count, 100);
    });
}

/// Membership is per bucket: an admin of one bucket has no role in another.
#[test]
fn roles_do_not_leak_between_buckets() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);
        create_bucket(2, 1);

        assert_noop!(
            StorageProvider::set_member(RuntimeOrigin::signed(1), 1, 3, Role::Reader),
            Error::<Test>::NotBucketAdmin
        );
        assert_noop!(
            StorageProvider::set_member(RuntimeOrigin::signed(2), 0, 3, Role::Reader),
            Error::<Test>::NotBucketAdmin
        );
        assert!(BucketMembers::<Test>::get(1, 1).is_none());
    });
}
