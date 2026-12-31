// SPDX-License-Identifier: Apache-2.0

use super::*;
use frame_support::traits::fungible::Inspect;
use storage_primitives::EndAction;

fn setup_active_agreement(provider: u64, client: u64, max_bytes: u64, duration: u64) -> u64 {
    register_provider(provider, 200);
    setup_agreement(provider, client, max_bytes, duration)
}

#[test]
fn end_agreement_pay_after_expiry() {
    new_test_ext().execute_with(|| {
        // Use non-zero price so there's real payment
        register_provider_with_settings(
            2,
            200,
            ProviderSettings {
                price_per_byte: 1,
                accepting_primary: true,
                ..Default::default()
            },
        );
        let bucket_id = setup_agreement(2, 1, 50, 100);

        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        let payment = agreement.payment_locked; // 1 * 50 * 100 = 5000
        assert_eq!(payment, 5000);

        let provider_balance_before = Balances::free_balance(2);

        // Wait past expiry but within settlement window
        run_to_block(agreement.expires_at + 1);

        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            EndAction::Pay
        ));

        // Provider receives full payment
        assert_eq!(Balances::free_balance(2), provider_balance_before + payment);
        // Agreement removed
        assert!(StorageAgreements::<Test>::get(bucket_id, 2).is_none());
        // Provider committed_bytes decreased
        let provider = Providers::<Test>::get(2).unwrap();
        assert_eq!(provider.committed_bytes, 0);
        // Full payment counted as lifetime revenue
        assert_eq!(provider.stats.lifetime_revenue, payment);
    });
}

/// Provider 2 with a price of 1 per byte, and its agreement with owner 1:
/// 50 bytes for 100 blocks, so 5000 locked.
fn setup_paid_agreement() -> (u64, StorageAgreement<Test>) {
    register_provider_with_settings(
        2,
        200,
        ProviderSettings {
            price_per_byte: 1,
            accepting_primary: true,
            ..Default::default()
        },
    );
    let bucket_id = setup_agreement(2, 1, 50, 100);
    let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
    (bucket_id, agreement)
}

#[test]
fn end_agreement_burn_burns_the_payment_and_takes_the_premium() {
    new_test_ext().execute_with(|| {
        let (bucket_id, agreement) = setup_paid_agreement();
        let payment = agreement.payment_locked;
        let premium = payment / 10;
        assert_eq!(payment, 5000);

        let provider_balance_before = Balances::free_balance(2);
        let owner_total_before = <Balances as Inspect<u64>>::total_balance(&1);

        run_to_block(agreement.expires_at + 1);
        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            EndAction::Burn
        ));

        // The provider gets nothing. The whole payment and the premium go to
        // `OnBurn`, not to `OnSlash`.
        assert_eq!(Balances::free_balance(2), provider_balance_before);
        assert_eq!(
            Balances::free_balance(BurnDestination::get()),
            payment + premium
        );
        assert_eq!(Balances::free_balance(TestTreasury::get()), 0);
        // The owner lost the payment from its hold and the premium from its
        // free balance.
        assert_eq!(held(HoldReason::AgreementPayment, 1), 0);
        assert_eq!(
            <Balances as Inspect<u64>>::total_balance(&1),
            owner_total_before - payment - premium
        );

        let stats = Providers::<Test>::get(2).unwrap().stats;
        assert_eq!(stats.agreements_burned, 1);
        assert_eq!(stats.amount_burned, payment);
        assert_eq!(stats.agreements_not_extended, 0);
        assert_eq!(stats.lifetime_revenue, 0);
        System::assert_has_event(
            Event::AgreementEnded {
                bucket_id,
                provider: 2,
                payment_to_provider: 0,
                burned: payment,
            }
            .into(),
        );
    });
}

/// An owner that cannot pay the premium cannot burn. It can still pay.
#[test]
fn end_agreement_burn_fails_without_free_balance_for_the_premium() {
    new_test_ext().execute_with(|| {
        let (bucket_id, agreement) = setup_paid_agreement();
        let premium = agreement.payment_locked / 10;
        // Leave the owner less free balance than the premium.
        let free = Balances::free_balance(1);
        assert_ok!(Balances::transfer_allow_death(
            RuntimeOrigin::signed(1),
            9,
            free - (premium - 1)
        ));

        run_to_block(agreement.expires_at + 1);
        assert_noop!(
            StorageProvider::end_agreement(RuntimeOrigin::signed(1), bucket_id, 2, EndAction::Burn),
            sp_runtime::TokenError::FundsUnavailable
        );
        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            EndAction::Pay
        ));
    });
}

/// An admin that is not the owner can end a primary agreement before expiry.
/// With a burn, the admin pays the premium and the owner's locked payment is
/// burned.
#[test]
fn early_burn_by_another_admin_takes_the_premium_from_that_admin() {
    new_test_ext().execute_with(|| {
        let (bucket_id, agreement) = setup_paid_agreement();
        let payment = agreement.payment_locked;
        let premium = payment / 10;
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket_id,
            4,
            Role::Admin
        ));
        let admin_free_before = Balances::free_balance(4);
        let owner_total_before = <Balances as Inspect<u64>>::total_balance(&1);

        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(4),
            bucket_id,
            2,
            EndAction::Burn
        ));

        assert_eq!(Balances::free_balance(4), admin_free_before - premium);
        assert_eq!(held(HoldReason::AgreementPayment, 1), 0);
        assert_eq!(
            <Balances as Inspect<u64>>::total_balance(&1),
            owner_total_before - payment
        );
        assert_eq!(
            Balances::free_balance(BurnDestination::get()),
            payment + premium
        );
    });
}

/// Burning an agreement with nothing locked moves no funds and does not
/// count as a burn in the provider's statistics.
#[test]
fn end_agreement_burn_of_a_free_agreement_is_not_counted() {
    new_test_ext().execute_with(|| {
        let bucket_id = setup_active_agreement(2, 1, 50, 100);
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        assert_eq!(agreement.payment_locked, 0);

        run_to_block(agreement.expires_at + 1);
        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            EndAction::Burn
        ));

        assert_eq!(Balances::free_balance(BurnDestination::get()), 0);
        let stats = Providers::<Test>::get(2).unwrap().stats;
        assert_eq!(stats.agreements_burned, 0);
        assert_eq!(stats.amount_burned, 0);
        assert_eq!(stats.agreements_not_extended, 1);
    });
}

#[test]
fn end_agreement_early_termination_by_admin() {
    new_test_ext().execute_with(|| {
        let bucket_id = setup_active_agreement(2, 1, 50, 100);

        // Early termination - admin (client 1) can end primary before expiry
        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            EndAction::Pay
        ));

        assert!(StorageAgreements::<Test>::get(bucket_id, 2).is_none());
        let provider = Providers::<Test>::get(2).unwrap();
        assert_eq!(provider.committed_bytes, 0);
    });
}

#[test]
fn end_agreement_fails_not_admin_early() {
    new_test_ext().execute_with(|| {
        let bucket_id = setup_active_agreement(2, 1, 50, 100);

        // Non-admin tries early termination
        assert_noop!(
            StorageProvider::end_agreement(RuntimeOrigin::signed(3), bucket_id, 2, EndAction::Pay),
            Error::<Test>::NotBucketAdmin
        );
    });
}

#[test]
fn end_agreement_fails_past_settlement() {
    new_test_ext().execute_with(|| {
        let bucket_id = setup_active_agreement(2, 1, 50, 100);
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();

        // Wait past settlement window (expiry + SettlementTimeout(50) + 1)
        run_to_block(agreement.expires_at + 51);

        assert_noop!(
            StorageProvider::end_agreement(RuntimeOrigin::signed(1), bucket_id, 2, EndAction::Pay),
            Error::<Test>::SettlementWindowPassed
        );
    });
}

#[test]
fn end_agreement_fails_not_found() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        create_bucket(1, 1);

        assert_noop!(
            StorageProvider::end_agreement(RuntimeOrigin::signed(1), 0, 2, EndAction::Pay),
            Error::<Test>::AgreementNotFound
        );
    });
}

#[test]
fn end_agreement_fails_not_owner_after_expiry() {
    new_test_ext().execute_with(|| {
        let bucket_id = setup_active_agreement(2, 1, 50, 100);
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();

        run_to_block(agreement.expires_at + 1);

        // Non-owner tries to end after expiry
        assert_noop!(
            StorageProvider::end_agreement(RuntimeOrigin::signed(3), bucket_id, 2, EndAction::Pay),
            Error::<Test>::NotAgreementOwner
        );
    });
}

#[test]
fn claim_expired_agreement_works() {
    new_test_ext().execute_with(|| {
        register_provider_with_settings(
            2,
            200,
            ProviderSettings {
                price_per_byte: 1,
                accepting_primary: true,
                ..Default::default()
            },
        );
        let bucket_id = setup_agreement(2, 1, 50, 100);
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        let payment = agreement.payment_locked;

        let provider_balance_before = Balances::free_balance(2);
        let owner_deposits_before = held(HoldReason::StorageDeposit, 1);

        // Wait past settlement deadline (expires_at + SettlementTimeout(50) + 1)
        run_to_block(agreement.expires_at + 51);

        assert_ok!(StorageProvider::claim_expired_agreement(
            RuntimeOrigin::signed(2),
            bucket_id,
            2
        ));

        assert_eq!(Balances::free_balance(2), provider_balance_before + payment);
        assert!(StorageAgreements::<Test>::get(bucket_id, 2).is_none());
        // The provider settled, but the record's deposit belongs to the owner.
        assert_eq!(
            held(HoldReason::StorageDeposit, 1),
            owner_deposits_before - 10
        );
    });
}

/// Anyone can settle after the owner's window. An account with no role in
/// the bucket claims for a slashed provider that does not act: the provider
/// is paid, the caller receives nothing, and the owner can delete the bucket.
#[test]
fn claim_expired_agreement_by_another_account_pays_the_provider() {
    new_test_ext().execute_with(|| {
        register_provider_with_settings(
            2,
            200,
            ProviderSettings {
                price_per_byte: 1,
                accepting_primary: true,
                ..Default::default()
            },
        );
        let bucket_id = setup_agreement(2, 1, 50, 100);
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        let payment = agreement.payment_locked;
        super::slash_provider_stake(2);

        run_to_block(agreement.expires_at + 51);
        assert_noop!(
            StorageProvider::end_agreement(RuntimeOrigin::signed(1), bucket_id, 2, EndAction::Pay),
            Error::<Test>::SettlementWindowPassed
        );

        let provider_free = Balances::free_balance(2);
        let caller_free = Balances::free_balance(5);
        assert_ok!(StorageProvider::claim_expired_agreement(
            RuntimeOrigin::signed(5),
            bucket_id,
            2
        ));

        assert_eq!(Balances::free_balance(2), provider_free + payment);
        assert_eq!(Balances::free_balance(5), caller_free);
        assert!(StorageAgreements::<Test>::get(bucket_id, 2).is_none());
        assert_eq!(held(HoldReason::AgreementPayment, 1), 0);

        assert_ok!(StorageProvider::delete_bucket(
            RuntimeOrigin::signed(1),
            bucket_id
        ));
        assert_eq!(held(HoldReason::StorageDeposit, 1), 0);
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn claim_expired_agreement_fails_not_expired() {
    new_test_ext().execute_with(|| {
        let bucket_id = setup_active_agreement(2, 1, 50, 100);

        assert_noop!(
            StorageProvider::claim_expired_agreement(RuntimeOrigin::signed(2), bucket_id, 2),
            Error::<Test>::AgreementNotExpired
        );
    });
}

#[test]
fn claim_expired_agreement_fails_within_settlement() {
    new_test_ext().execute_with(|| {
        let bucket_id = setup_active_agreement(2, 1, 50, 100);
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();

        // Past expiry but within settlement window
        run_to_block(agreement.expires_at + 1);

        assert_noop!(
            StorageProvider::claim_expired_agreement(RuntimeOrigin::signed(2), bucket_id, 2),
            Error::<Test>::AgreementNotExpired
        );
    });
}
