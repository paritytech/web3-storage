// SPDX-License-Identifier: Apache-2.0

use super::*;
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

#[test]
fn end_agreement_burn_after_expiry() {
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
        let payment = agreement.payment_locked; // 5000

        let provider_balance_before = Balances::free_balance(2);
        let treasury_balance_before = Balances::free_balance(999);

        run_to_block(agreement.expires_at + 1);

        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            EndAction::Burn { burn_percent: 50 }
        ));

        // 50% burned → treasury, 50% to provider
        let burned = payment / 2;
        let to_provider = payment - burned;
        assert_eq!(
            Balances::free_balance(2),
            provider_balance_before + to_provider
        );
        assert_eq!(
            Balances::free_balance(999),
            treasury_balance_before + burned
        );
        // Only the unburned portion counts as lifetime revenue, not the
        // full locked payment.
        assert_eq!(
            Providers::<Test>::get(2).unwrap().stats.lifetime_revenue,
            to_provider
        );
    });
}

#[test]
fn end_agreement_burn_above_100_percent_burns_the_whole_payment() {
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
        let provider_balance_before = Balances::free_balance(2);
        let treasury_balance_before = Balances::free_balance(999);

        run_to_block(agreement.expires_at + 1);
        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            EndAction::Burn { burn_percent: 200 }
        ));

        assert_eq!(Balances::free_balance(2), provider_balance_before);
        assert_eq!(
            Balances::free_balance(999),
            treasury_balance_before + agreement.payment_locked
        );
    });
}

/// The owner, who is also the bucket admin, cannot end a primary agreement
/// before `expires_at`, with `Pay` or with `Burn`. The call works from
/// `expires_at`.
#[test]
fn end_agreement_fails_before_expiry() {
    new_test_ext().execute_with(|| {
        let bucket_id = setup_active_agreement(2, 1, 50, 100);
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();

        run_to_block(agreement.expires_at - 1);
        for action in [EndAction::Pay, EndAction::Burn { burn_percent: 100 }] {
            assert_noop!(
                StorageProvider::end_agreement(RuntimeOrigin::signed(1), bucket_id, 2, action),
                Error::<Test>::AgreementNotExpired
            );
        }

        run_to_block(agreement.expires_at);
        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            EndAction::Pay
        ));
        System::assert_has_event(
            Event::PrimaryProviderRemoved {
                bucket_id,
                provider: 2,
                reason: RemovalReason::Expired,
            }
            .into(),
        );
        assert!(StorageAgreements::<Test>::get(bucket_id, 2).is_none());
        assert_eq!(Providers::<Test>::get(2).unwrap().committed_bytes, 0);
    });
}

/// A bucket admin that does not own the agreement cannot end it, before or
/// after `expires_at`.
#[test]
fn end_agreement_fails_for_an_admin_that_is_not_the_owner() {
    new_test_ext().execute_with(|| {
        let bucket_id = setup_active_agreement(2, 1, 50, 100);
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket_id,
            3,
            Role::Admin
        ));

        for block in [agreement.expires_at - 1, agreement.expires_at] {
            run_to_block(block);
            assert_noop!(
                StorageProvider::end_agreement(
                    RuntimeOrigin::signed(3),
                    bucket_id,
                    2,
                    EndAction::Pay
                ),
                Error::<Test>::NotAgreementOwner
            );
        }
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
