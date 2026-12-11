// SPDX-License-Identifier: Apache-2.0

//! Ownership transfer: the escrow follows the owner, and every owner-only
//! call follows with it. The owner of a primary agreement is always a bucket
//! admin.

use super::*;

const PROVIDER: u64 = 2;
const OWNER: u64 = 1;
const NEW_OWNER: u64 = 4;

fn transfer(
    who: u64,
    bucket_id: u64,
    provider: u64,
    new_owner: u64,
) -> frame_support::pallet_prelude::DispatchResult {
    StorageProvider::transfer_agreement_ownership(
        RuntimeOrigin::signed(who),
        bucket_id,
        provider,
        new_owner,
    )
}

/// Opens a primary agreement between `PROVIDER` and `OWNER` and makes
/// `NEW_OWNER` an admin of the bucket, so that it can receive the agreement.
fn primary_agreement_with_second_admin() -> u64 {
    priced_provider(PROVIDER, 200);
    let bucket_id = setup_agreement(PROVIDER, OWNER, 50, 100);
    add_admin(bucket_id, NEW_OWNER);
    bucket_id
}

fn add_admin(bucket_id: u64, member: u64) {
    assert_ok!(StorageProvider::set_member(
        RuntimeOrigin::signed(OWNER),
        bucket_id,
        member,
        Role::Admin
    ));
}

#[test]
fn transfer_moves_owner_and_escrow_together() {
    new_test_ext().execute_with(|| {
        // Events are only recorded from block 1 on.
        System::set_block_number(1);
        let bucket_id = primary_agreement_with_second_admin();
        let escrow = held(HoldReason::AgreementPayment, OWNER);
        assert!(escrow > 0, "test needs a non-zero escrow to be meaningful");

        assert_ok!(transfer(OWNER, bucket_id, PROVIDER, NEW_OWNER));

        let agreement = StorageAgreements::<Test>::get(bucket_id, PROVIDER).unwrap();
        assert_eq!(agreement.owner, NEW_OWNER);
        assert_eq!(held(HoldReason::AgreementPayment, OWNER), 0);
        assert_eq!(held(HoldReason::AgreementPayment, NEW_OWNER), escrow);
        System::assert_has_event(
            Event::<Test>::AgreementOwnershipTransferred {
                bucket_id,
                provider: PROVIDER,
                old_owner: OWNER,
                new_owner: NEW_OWNER,
                escrow,
            }
            .into(),
        );
        assert_ok!(StorageProvider::do_try_state());
    });
}

/// A transfer must not take funds from an account that did not sign it, so
/// the agreement's storage deposit stays on the account that opened it.
#[test]
fn transfer_leaves_the_storage_deposit_on_the_depositor() {
    new_test_ext().execute_with(|| {
        let bucket_id = primary_agreement_with_second_admin();
        let owner_deposits = held(HoldReason::StorageDeposit, OWNER);

        assert_ok!(transfer(OWNER, bucket_id, PROVIDER, NEW_OWNER));

        assert_eq!(held(HoldReason::StorageDeposit, OWNER), owner_deposits);
        assert_eq!(held(HoldReason::StorageDeposit, NEW_OWNER), 0);
        assert_ok!(StorageProvider::do_try_state());
    });
}

/// The recipient pays nothing, so an account with only the existential
/// deposit can receive an agreement.
#[test]
fn transfer_to_an_account_with_only_the_existential_deposit_succeeds() {
    new_test_ext().execute_with(|| {
        let bucket_id = primary_agreement_with_second_admin();
        assert_ok!(Balances::force_set_balance(
            RuntimeOrigin::root(),
            NEW_OWNER,
            1
        ));

        assert_ok!(transfer(OWNER, bucket_id, PROVIDER, NEW_OWNER));

        assert_eq!(Balances::free_balance(NEW_OWNER), 1);
        assert_ok!(StorageProvider::do_try_state());
    });
}

/// The deposit returns to the account that paid it, not to whoever owns the
/// agreement when it ends.
#[test]
fn ending_a_transferred_agreement_refunds_the_depositor() {
    new_test_ext().execute_with(|| {
        let bucket_id = primary_agreement_with_second_admin();
        assert_ok!(transfer(OWNER, bucket_id, PROVIDER, NEW_OWNER));
        let owner_deposits = held(HoldReason::StorageDeposit, OWNER);
        let expires_at = StorageAgreements::<Test>::get(bucket_id, PROVIDER)
            .unwrap()
            .expires_at;
        run_to_block(expires_at + 1);

        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(NEW_OWNER),
            bucket_id,
            PROVIDER,
            storage_primitives::EndAction::Pay
        ));

        assert_eq!(held(HoldReason::StorageDeposit, OWNER), owner_deposits - 10);
        assert_eq!(held(HoldReason::StorageDeposit, NEW_OWNER), 0);
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn only_the_owner_can_transfer_and_only_to_someone_else() {
    new_test_ext().execute_with(|| {
        let bucket_id = primary_agreement_with_second_admin();

        assert_noop!(
            transfer(3, bucket_id, PROVIDER, NEW_OWNER),
            Error::<Test>::NotAgreementOwner
        );
        assert_noop!(
            transfer(OWNER, bucket_id, PROVIDER, OWNER),
            Error::<Test>::TransferToSelf
        );
        assert_noop!(
            transfer(OWNER, 999, PROVIDER, NEW_OWNER),
            Error::<Test>::AgreementNotFound
        );
    });
}

#[test]
fn owner_only_calls_follow_the_transfer() {
    new_test_ext().execute_with(|| {
        let bucket_id = primary_agreement_with_second_admin();
        assert_ok!(transfer(OWNER, bucket_id, PROVIDER, NEW_OWNER));

        assert_noop!(
            StorageProvider::top_up_agreement(
                RuntimeOrigin::signed(OWNER),
                bucket_id,
                PROVIDER,
                10,
                10_000
            ),
            Error::<Test>::NotAgreementOwner
        );
        assert_ok!(StorageProvider::top_up_agreement(
            RuntimeOrigin::signed(NEW_OWNER),
            bucket_id,
            PROVIDER,
            10,
            10_000
        ));

        assert_noop!(
            StorageProvider::extend_agreement(
                RuntimeOrigin::signed(OWNER),
                bucket_id,
                PROVIDER,
                50,
                10_000
            ),
            Error::<Test>::NotAgreementOwner
        );
        assert_ok!(StorageProvider::extend_agreement(
            RuntimeOrigin::signed(NEW_OWNER),
            bucket_id,
            PROVIDER,
            50,
            10_000
        ));

        // The new owner can hand it on again, to another admin.
        add_admin(bucket_id, 5);
        assert_ok!(transfer(NEW_OWNER, bucket_id, PROVIDER, 5));
        assert_eq!(
            StorageAgreements::<Test>::get(bucket_id, PROVIDER)
                .unwrap()
                .owner,
            5
        );
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn replica_transfer_moves_the_sync_balance_too() {
    new_test_ext().execute_with(|| {
        const REPLICA: u64 = 3;
        replica_provider(REPLICA, 200);
        let bucket_id = create_bucket(OWNER, 1);
        setup_replica_agreement(
            REPLICA,
            OWNER,
            bucket_id,
            50,
            100,
            storage_primitives::ReplicaTerms {
                sync_balance: 100,
                min_sync_interval: 10,
                sync_price: 10,
            },
        );
        let fee = StorageAgreements::<Test>::get(bucket_id, REPLICA)
            .unwrap()
            .payment_locked;
        assert_eq!(held(HoldReason::AgreementPayment, OWNER), fee + 100);

        // `NEW_OWNER` is not a member: a replica agreement can go to any
        // account.
        assert_ok!(transfer(OWNER, bucket_id, REPLICA, NEW_OWNER));

        assert_eq!(held(HoldReason::AgreementPayment, OWNER), 0);
        assert_eq!(held(HoldReason::AgreementPayment, NEW_OWNER), fee + 100);
        assert_ok!(StorageProvider::do_try_state());
    });
}

/// The owner of a primary agreement is always an admin of the bucket.
#[test]
fn primary_transfer_fails_for_a_new_owner_that_is_not_an_admin() {
    new_test_ext().execute_with(|| {
        priced_provider(PROVIDER, 200);
        let bucket_id = setup_agreement(PROVIDER, OWNER, 50, 100);

        // Not a member.
        assert_noop!(
            transfer(OWNER, bucket_id, PROVIDER, NEW_OWNER),
            Error::<Test>::NewOwnerNotAdmin
        );

        // A member that is not an admin.
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(OWNER),
            bucket_id,
            NEW_OWNER,
            Role::Writer
        ));
        assert_noop!(
            transfer(OWNER, bucket_id, PROVIDER, NEW_OWNER),
            Error::<Test>::NewOwnerNotAdmin
        );

        add_admin(bucket_id, NEW_OWNER);
        assert_ok!(transfer(OWNER, bucket_id, PROVIDER, NEW_OWNER));
        assert_ok!(StorageProvider::do_try_state());
    });
}

fn step_down(admin: u64, bucket_id: u64) -> frame_support::pallet_prelude::DispatchResult {
    StorageProvider::set_member(RuntimeOrigin::signed(admin), bucket_id, admin, Role::Writer)
}

fn remove_self(admin: u64, bucket_id: u64) -> frame_support::pallet_prelude::DispatchResult {
    StorageProvider::remove_member(RuntimeOrigin::signed(admin), bucket_id, admin)
}

#[test]
fn admin_that_owns_a_primary_agreement_cannot_step_down() {
    new_test_ext().execute_with(|| {
        let bucket_id = primary_agreement_with_second_admin();

        assert_noop!(
            step_down(OWNER, bucket_id),
            Error::<Test>::OwnsPrimaryAgreement
        );
        assert_noop!(
            remove_self(OWNER, bucket_id),
            Error::<Test>::OwnsPrimaryAgreement
        );

        // An admin that owns no primary agreement can step down.
        assert_ok!(step_down(NEW_OWNER, bucket_id));
    });
}

#[test]
fn admin_can_step_down_after_transferring_the_primary_agreement() {
    new_test_ext().execute_with(|| {
        let bucket_id = primary_agreement_with_second_admin();
        assert_ok!(transfer(OWNER, bucket_id, PROVIDER, NEW_OWNER));

        // The restriction moved to the new owner.
        assert_noop!(
            remove_self(NEW_OWNER, bucket_id),
            Error::<Test>::OwnsPrimaryAgreement
        );
        assert_ok!(remove_self(OWNER, bucket_id));
        assert_ok!(StorageProvider::do_try_state());
    });
}

/// The check reads every primary agreement of the bucket.
#[test]
fn admin_that_owns_one_of_two_primary_agreements_cannot_step_down() {
    new_test_ext().execute_with(|| {
        const SECOND: u64 = 3;
        let bucket_id = primary_agreement_with_second_admin();
        register_provider(SECOND, 200);
        setup_added_primary(SECOND, OWNER, bucket_id, 50, 100);

        assert_ok!(transfer(OWNER, bucket_id, PROVIDER, NEW_OWNER));
        assert_noop!(
            remove_self(OWNER, bucket_id),
            Error::<Test>::OwnsPrimaryAgreement
        );

        assert_ok!(transfer(OWNER, bucket_id, SECOND, NEW_OWNER));
        assert_ok!(remove_self(OWNER, bucket_id));
        assert_ok!(StorageProvider::do_try_state());
    });
}

/// An expired agreement still has an owner until it is settled.
#[test]
fn admin_can_step_down_after_settling_the_expired_agreement() {
    new_test_ext().execute_with(|| {
        let bucket_id = primary_agreement_with_second_admin();
        let expires_at = StorageAgreements::<Test>::get(bucket_id, PROVIDER)
            .unwrap()
            .expires_at;
        run_to_block(expires_at);
        assert_noop!(
            step_down(OWNER, bucket_id),
            Error::<Test>::OwnsPrimaryAgreement
        );

        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(OWNER),
            bucket_id,
            PROVIDER,
            storage_primitives::EndAction::Pay
        ));
        assert_ok!(step_down(OWNER, bucket_id));
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn admin_that_owns_a_replica_agreement_can_step_down() {
    new_test_ext().execute_with(|| {
        const REPLICA: u64 = 3;
        replica_provider(REPLICA, 200);
        let bucket_id = create_bucket(OWNER, 1);
        add_admin(bucket_id, NEW_OWNER);
        setup_replica_agreement(
            REPLICA,
            OWNER,
            bucket_id,
            50,
            100,
            storage_primitives::ReplicaTerms {
                sync_balance: 100,
                min_sync_interval: 10,
                sync_price: 10,
            },
        );

        assert_ok!(remove_self(OWNER, bucket_id));
        assert_ok!(StorageProvider::do_try_state());
    });
}
