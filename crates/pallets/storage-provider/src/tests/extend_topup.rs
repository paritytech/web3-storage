// SPDX-License-Identifier: Apache-2.0

use super::*;
use storage_primitives::EndAction;

#[test]
fn extend_agreement_adds_the_duration_to_the_expiry() {
    new_test_ext().execute_with(|| {
        priced_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 10, 100); // payment = 1 * 10 * 100 = 1000
        let before = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();

        run_to_block(before.started_at + 40);
        assert_ok!(StorageProvider::extend_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            50,
            10_000
        ));

        let after = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        assert_eq!(after.expires_at, before.expires_at + 50);
        // The escrow pays the remaining term once: 60 blocks left of the old
        // term plus the 50 added, at 10 bytes and price 1.
        assert_eq!(after.payment_locked, 10 * (60 + 50));
    });
}

#[test]
fn zero_length_extension_pays_the_elapsed_period_and_keeps_the_expiry() {
    new_test_ext().execute_with(|| {
        priced_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 10, 100); // payment = 1 * 10 * 100 = 1000
        let before = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        let provider_free_before = Balances::free_balance(2);
        let caller_free_before = Balances::free_balance(4);

        // Account 4 has no role on the bucket. The default `min_duration`
        // is 0.
        run_to_block(before.started_at + 40);
        assert_ok!(StorageProvider::extend_agreement(
            RuntimeOrigin::signed(4),
            bucket_id,
            2,
            0,
            0
        ));

        // 40 of the 100 blocks elapsed.
        let after = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        assert_eq!(after.expires_at, before.expires_at);
        assert_eq!(after.started_at, before.started_at + 40);
        assert_eq!(after.payment_locked, 600);
        assert_eq!(Balances::free_balance(2), provider_free_before + 400);
        assert_eq!(Balances::free_balance(4), caller_free_before);
        System::assert_last_event(
            Event::<Test>::AgreementExtended {
                bucket_id,
                provider: 2,
                new_expires_at: before.expires_at,
                payment: 0,
            }
            .into(),
        );
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn extend_agreement_fails_expiry_overflow() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 100);

        assert_noop!(
            StorageProvider::extend_agreement(RuntimeOrigin::signed(1), bucket_id, 2, u64::MAX, 0),
            Error::<Test>::ArithmeticOverflow
        );
    });
}

#[test]
fn extend_agreement_applies_the_provider_duration_limits() {
    new_test_ext().execute_with(|| {
        register_provider_with_settings(
            2,
            200,
            ProviderSettings {
                min_duration: 50,
                max_duration: 120,
                accepting_primary: true,
                ..Default::default()
            },
        );
        let bucket_id = setup_agreement(2, 1, 50, 100);
        let started_at = StorageAgreements::<Test>::get(bucket_id, 2)
            .unwrap()
            .started_at;
        let extend = |additional_duration| {
            StorageProvider::extend_agreement(
                RuntimeOrigin::signed(1),
                bucket_id,
                2,
                additional_duration,
                10_000,
            )
        };

        // 100 blocks remain. The minimum extension of 50 blocks gives 150,
        // above the maximum of 120.
        assert_noop!(extend(50), Error::<Test>::DurationTooLong);

        // 70 blocks remain. 49 more are below the minimum. 51 more give 121,
        // above the maximum. 50 more give exactly the maximum.
        run_to_block(started_at + 30);
        assert_noop!(extend(49), Error::<Test>::DurationTooShort);
        assert_noop!(extend(51), Error::<Test>::DurationTooLong);
        assert_ok!(extend(50));
    });
}

#[test]
fn consecutive_extensions_pay_each_elapsed_period_once() {
    new_test_ext().execute_with(|| {
        priced_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 10, 100); // payment = 1 * 10 * 100 = 1000
        let started_at = StorageAgreements::<Test>::get(bucket_id, 2)
            .unwrap()
            .started_at;
        let provider_free_before = Balances::free_balance(2);

        run_to_block(started_at + 40);
        assert_ok!(StorageProvider::extend_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            50,
            10_000
        ));
        run_to_block(started_at + 80);
        assert_ok!(StorageProvider::extend_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            20,
            10_000
        ));

        // 80 blocks elapsed at 10 bytes and price 1.
        assert_eq!(Balances::free_balance(2), provider_free_before + 10 * 80);
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        assert_eq!(agreement.expires_at, started_at + 100 + 50 + 20);
        assert_eq!(agreement.payment_locked, 10 * (100 + 50 + 20 - 80));
        assert_eq!(
            held(HoldReason::AgreementPayment, 1),
            agreement.payment_locked
        );
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn extension_at_a_higher_price_pays_later_periods_by_share_of_the_escrow() {
    new_test_ext().execute_with(|| {
        priced_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 10, 100); // payment = 1 * 10 * 100 = 1000
        let started_at = StorageAgreements::<Test>::get(bucket_id, 2)
            .unwrap()
            .started_at;
        assert_ok!(StorageProvider::update_provider_settings(
            RuntimeOrigin::signed(2),
            ProviderSettings {
                price_per_byte: 10,
                accepting_primary: true,
                ..Default::default()
            }
        ));

        // At the higher price only the owner extends.
        run_to_block(started_at + 10);
        assert_noop!(
            StorageProvider::extend_agreement(RuntimeOrigin::signed(5), bucket_id, 2, 10, 10_000),
            Error::<Test>::NotAgreementOwner
        );
        assert_ok!(StorageProvider::extend_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            10,
            10_000
        ));
        // 90 blocks paid at price 1 plus 10 blocks paid at price 10.
        let locked = StorageAgreements::<Test>::get(bucket_id, 2)
            .unwrap()
            .payment_locked;
        assert_eq!(locked, 900 + 1000);

        // The agreement now records price 10, so any account extends. The
        // provider receives 19/100 of `payment_locked`: 19 of the 100 blocks
        // of the term elapsed. It does not receive 19 blocks at price 10.
        run_to_block(started_at + 29);
        let provider_free_before = Balances::free_balance(2);
        assert_ok!(StorageProvider::extend_agreement(
            RuntimeOrigin::signed(5),
            bucket_id,
            2,
            1,
            10_000
        ));
        assert_eq!(
            Balances::free_balance(2),
            provider_free_before + locked * 19 / 100
        );
    });
}

#[test]
fn extend_agreement_counts_elapsed_payment_as_lifetime_revenue() {
    new_test_ext().execute_with(|| {
        register_provider_with_settings(
            2,
            200,
            ProviderSettings {
                price_per_byte: 1,
                accepting_primary: true,
                accepting_extensions: true,
                ..Default::default()
            },
        );
        let bucket_id = setup_agreement(2, 1, 10, 100); // payment = 1 * 10 * 100 = 1000

        // Advance partway through the term so `elapsed_payment` is non-zero;
        // extending immediately at creation would settle nothing.
        run_to_block(40);

        assert_ok!(StorageProvider::extend_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            50,
            10_000
        ));

        let elapsed_payment = 10 * 40; // price(1) * max_bytes * elapsed
        assert_eq!(
            Providers::<Test>::get(2).unwrap().stats.lifetime_revenue,
            elapsed_payment
        );
    });
}

#[test]
fn extend_agreement_fails_extensions_blocked() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 100);

        // Provider blocks extensions on this agreement
        assert_ok!(StorageProvider::set_extensions_blocked(
            RuntimeOrigin::signed(2),
            bucket_id,
            true
        ));

        assert_noop!(
            StorageProvider::extend_agreement(RuntimeOrigin::signed(1), bucket_id, 2, 50, 10000),
            Error::<Test>::AgreementExtensionsBlocked
        );
    });
}

#[test]
fn extend_agreement_fails_provider_not_accepting_extensions() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 100);

        // Provider disables extensions globally
        assert_ok!(StorageProvider::update_provider_settings(
            RuntimeOrigin::signed(2),
            ProviderSettings {
                accepting_extensions: false,
                accepting_primary: true,
                ..Default::default()
            }
        ));

        assert_noop!(
            StorageProvider::extend_agreement(RuntimeOrigin::signed(1), bucket_id, 2, 50, 10000),
            Error::<Test>::ProviderNotAcceptingExtensions
        );
    });
}

#[test]
fn extend_agreement_fails_payment_too_low() {
    new_test_ext().execute_with(|| {
        register_provider_with_settings(
            2,
            200,
            ProviderSettings {
                price_per_byte: 1,
                accepting_primary: true,
                accepting_extensions: true,
                ..Default::default()
            },
        );
        let bucket_id = setup_agreement(2, 1, 50, 100);

        // Extension payment = 1 * 50 * 50 = 2500, but max_payment = 1
        assert_noop!(
            StorageProvider::extend_agreement(
                RuntimeOrigin::signed(1),
                bucket_id,
                2,
                50,
                1 // way too low
            ),
            Error::<Test>::PaymentExceedsMax
        );
    });
}

#[test]
fn extend_agreement_fails_no_agreement() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        create_bucket(1, 1);

        assert_noop!(
            StorageProvider::extend_agreement(RuntimeOrigin::signed(1), 0, 2, 50, 10000),
            Error::<Test>::AgreementNotFound
        );
    });
}

#[test]
fn top_up_and_extend_ignore_min_agreement_bytes_raised_after_agreement() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 100);

        // The provider raises its minimum above the live agreement's size.
        assert_ok!(StorageProvider::update_provider_settings(
            RuntimeOrigin::signed(2),
            ProviderSettings {
                accepting_primary: true,
                min_agreement_bytes: 100,
                ..Default::default()
            }
        ));

        assert_ok!(StorageProvider::top_up_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            20,
            10000
        ));
        assert_ok!(StorageProvider::extend_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            50,
            10000
        ));
        assert_eq!(
            StorageAgreements::<Test>::get(bucket_id, 2)
                .unwrap()
                .max_bytes,
            70
        );
    });
}

#[test]
fn top_up_agreement_works() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 100);

        let agreement_before = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();

        assert_ok!(StorageProvider::top_up_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            20,    // additional bytes
            10000  // max_payment
        ));

        let agreement_after = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        assert_eq!(agreement_after.max_bytes, agreement_before.max_bytes + 20);
        // Provider committed_bytes should increase
        let provider = Providers::<Test>::get(2).unwrap();
        assert_eq!(provider.committed_bytes, 50 + 20);
    });
}

#[test]
fn extension_after_top_up_pays_each_block_once() {
    new_test_ext().execute_with(|| {
        priced_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 10, 100); // payment = 1 * 10 * 100 = 1000
        let before = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        let provider_free_before = Balances::free_balance(2);

        // The top-up pays the provider for 60 blocks at 10 bytes. Its own
        // payment covers 5 bytes over the remaining 40 blocks.
        run_to_block(before.started_at + 60);
        assert_ok!(StorageProvider::top_up_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            5,
            10_000
        ));
        System::assert_last_event(
            Event::<Test>::AgreementToppedUp {
                bucket_id,
                provider: 2,
                amount: 5 * 40,
                new_max_bytes: 15,
            }
            .into(),
        );
        let after = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        assert_eq!(after.started_at, before.started_at + 60);
        assert_eq!(after.expires_at, before.expires_at);
        assert_eq!(after.payment_locked, 15 * 40);
        assert_eq!(Balances::free_balance(2), provider_free_before + 10 * 60);
        assert_eq!(
            Providers::<Test>::get(2).unwrap().stats.lifetime_revenue,
            10 * 60
        );

        // The extension pays 30 blocks at 15 bytes. Without the settlement
        // at the top-up it would pay 90/100 of 1200, which is 1080.
        run_to_block(before.started_at + 90);
        assert_ok!(StorageProvider::extend_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            0,
            0
        ));
        assert_eq!(
            Balances::free_balance(2),
            provider_free_before + 10 * 60 + 15 * 30
        );
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        assert_eq!(agreement.payment_locked, 15 * 10);
        assert_eq!(
            held(HoldReason::AgreementPayment, 1),
            agreement.payment_locked
        );
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn top_up_rounds_the_elapsed_payment_down() {
    new_test_ext().execute_with(|| {
        priced_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 10, 100); // payment = 1 * 10 * 100 = 1000
        let started_at = StorageAgreements::<Test>::get(bucket_id, 2)
            .unwrap()
            .started_at;
        assert_ok!(StorageProvider::update_provider_settings(
            RuntimeOrigin::signed(2),
            ProviderSettings {
                price_per_byte: 2,
                accepting_primary: true,
                ..Default::default()
            }
        ));

        // 90 blocks paid at price 1 plus 7 blocks paid at price 2.
        run_to_block(started_at + 10);
        assert_ok!(StorageProvider::extend_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            7,
            10_000
        ));
        let locked = StorageAgreements::<Test>::get(bucket_id, 2)
            .unwrap()
            .payment_locked;
        assert_eq!(locked, 900 + 140);

        // 20 of the 97 blocks elapsed: 1040 * 20 / 97 = 214.4. The top-up
        // pays 3 bytes over the remaining 77 blocks at price 2.
        run_to_block(started_at + 30);
        let provider_free_before = Balances::free_balance(2);
        assert_ok!(StorageProvider::top_up_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            3,
            10_000
        ));
        assert_eq!(Balances::free_balance(2), provider_free_before + 214);
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        assert_eq!(agreement.payment_locked, locked - 214 + 2 * 3 * 77);
        assert_eq!(
            held(HoldReason::AgreementPayment, 1),
            agreement.payment_locked
        );
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn zero_byte_top_up_pays_the_elapsed_period_and_changes_nothing_else() {
    new_test_ext().execute_with(|| {
        priced_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 10, 100); // payment = 1 * 10 * 100 = 1000
        let before = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        let provider_free_before = Balances::free_balance(2);
        let owner_free_before = Balances::free_balance(1);
        let committed_before = Providers::<Test>::get(2).unwrap().committed_bytes;

        run_to_block(before.started_at + 60);
        assert_ok!(StorageProvider::top_up_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            0,
            0
        ));

        System::assert_last_event(
            Event::<Test>::AgreementToppedUp {
                bucket_id,
                provider: 2,
                amount: 0,
                new_max_bytes: 10,
            }
            .into(),
        );
        let after = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        assert_eq!(after.started_at, before.started_at + 60);
        assert_eq!(after.expires_at, before.expires_at);
        assert_eq!(after.max_bytes, before.max_bytes);
        // 60 of the 100 blocks elapsed: 1000 * 60 / 100 = 600 paid, 400
        // remains locked.
        assert_eq!(after.payment_locked, 400);
        assert_eq!(Balances::free_balance(2), provider_free_before + 600);
        assert_eq!(
            Providers::<Test>::get(2).unwrap().stats.lifetime_revenue,
            600
        );
        assert_eq!(Balances::free_balance(1), owner_free_before);
        assert_eq!(
            Providers::<Test>::get(2).unwrap().committed_bytes,
            committed_before
        );
        assert_eq!(held(HoldReason::AgreementPayment, 1), after.payment_locked);
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn top_up_of_a_replica_agreement_pays_the_elapsed_period_and_keeps_the_sync_balance() {
    new_test_ext().execute_with(|| {
        replica_provider(2, 200);
        let bucket_id = create_bucket(1, 1);
        // fee = 1 * 50 * 100 = 5000, plus the sync balance
        let params = replica_params();
        let sync_balance = params.sync_balance;
        setup_replica_agreement(2, 1, bucket_id, 50, 100, params);
        let before = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        assert_eq!(before.payment_locked, 5000);
        let provider_free_before = Balances::free_balance(2);

        // The top-up pays the provider for 60 blocks at 50 bytes. Its own
        // payment covers 10 bytes over the remaining 40 blocks.
        run_to_block(before.started_at + 60);
        assert_ok!(StorageProvider::top_up_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            10,
            10_000
        ));

        let after = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        assert_eq!(after.started_at, before.started_at + 60);
        assert_eq!(after.expires_at, before.expires_at);
        assert_eq!(after.max_bytes, 60);
        assert_eq!(after.payment_locked, 60 * 40);
        assert_eq!(after.role, before.role);
        assert_eq!(Balances::free_balance(2), provider_free_before + 50 * 60);
        assert_eq!(
            Providers::<Test>::get(2).unwrap().stats.lifetime_revenue,
            50 * 60
        );
        // The hold is the fee plus the unspent sync balance.
        assert_eq!(
            held(HoldReason::AgreementPayment, 1),
            after.payment_locked + sync_balance
        );
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn top_up_agreement_fails_expired() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 100);
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();

        run_to_block(agreement.expires_at);

        assert_noop!(
            StorageProvider::top_up_agreement(RuntimeOrigin::signed(1), bucket_id, 2, 20, 10000),
            Error::<Test>::AgreementExpired
        );
    });
}

#[test]
fn top_up_agreement_fails_not_owner() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 100);

        assert_noop!(
            StorageProvider::top_up_agreement(RuntimeOrigin::signed(3), bucket_id, 2, 20, 10000),
            Error::<Test>::NotAgreementOwner
        );
    });
}

#[test]
fn top_up_agreement_fails_payment_exceeds_max() {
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

        // 40 blocks elapsed, so the rejected call must roll back the payment
        // for the elapsed period.
        // additional payment = price_per_byte(1) * additional_bytes(20) * remaining(60) = 1200
        run_to_block(40);
        assert_noop!(
            StorageProvider::top_up_agreement(
                RuntimeOrigin::signed(1),
                bucket_id,
                2,
                20,
                1 // way too low
            ),
            Error::<Test>::PaymentExceedsMax
        );
    });
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "Defensive failure")]
fn subtract_committed_bytes_panics_on_underflow() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let mut provider = Providers::<Test>::get(2).unwrap();
        StorageProvider::subtract_committed_bytes(&mut provider, 1);
    });
}

#[test]
fn extend_agreement_fails_after_expiry() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 100);
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();

        run_to_block(agreement.expires_at);

        // Expired agreements settle via end_agreement /
        // claim_expired_agreement; extending would pay for dead time.
        assert_noop!(
            StorageProvider::extend_agreement(RuntimeOrigin::signed(1), bucket_id, 2, 50, 10_000),
            Error::<Test>::AgreementExpired
        );
    });
}

#[test]
fn top_up_agreement_fails_capacity_exceeded() {
    new_test_ext().execute_with(|| {
        register_provider_with_settings(
            2,
            200,
            ProviderSettings {
                accepting_primary: true,
                max_capacity: 60,
                ..Default::default()
            },
        );
        let bucket_id = setup_agreement(2, 1, 50, 100);

        assert_noop!(
            StorageProvider::top_up_agreement(RuntimeOrigin::signed(1), bucket_id, 2, 11, 0),
            Error::<Test>::CapacityExceeded
        );

        // A top-up that reaches `max_capacity` exactly is accepted.
        assert_ok!(StorageProvider::top_up_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            10,
            0
        ));
        assert_eq!(Providers::<Test>::get(2).unwrap().committed_bytes, 60);
    });
}

#[test]
fn top_up_agreement_fails_insufficient_stake() {
    new_test_ext().execute_with(|| {
        // Stake 200 backs 200 bytes at the mock's `MinStakePerByte` of 1. Two
        // agreements commit 100 of them.
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 100);
        setup_agreement(2, 3, 50, 100);

        assert_noop!(
            StorageProvider::top_up_agreement(RuntimeOrigin::signed(1), bucket_id, 2, 101, 0),
            Error::<Test>::InsufficientStakeForBytes
        );

        // A top-up that uses the whole stake is accepted.
        assert_ok!(StorageProvider::top_up_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            100,
            0
        ));
        assert_eq!(Providers::<Test>::get(2).unwrap().committed_bytes, 200);
    });
}

#[test]
fn top_up_agreement_overflow_keeps_committed_bytes() {
    new_test_ext().execute_with(|| {
        // Price 0, so the top-up costs nothing and only the byte checks apply.
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 100);
        setup_agreement(2, 3, 50, 100);

        // `agreement.max_bytes` reaches `u64::MAX` without overflow; the
        // provider's `committed_bytes` (100) plus the same amount overflows `u64`.
        assert_noop!(
            StorageProvider::top_up_agreement(
                RuntimeOrigin::signed(1),
                bucket_id,
                2,
                u64::MAX - 50,
                0
            ),
            Error::<Test>::ArithmeticOverflow
        );

        // Ending the first agreement leaves the second one counted, so the
        // provider cannot deregister.
        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            EndAction::Pay
        ));
        assert_eq!(Providers::<Test>::get(2).unwrap().committed_bytes, 50);
        assert_noop!(
            StorageProvider::deregister_provider(RuntimeOrigin::signed(2)),
            Error::<Test>::ProviderHasActiveAgreements
        );
    });
}
