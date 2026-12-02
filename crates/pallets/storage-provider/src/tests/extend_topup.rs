// SPDX-License-Identifier: Apache-2.0

use super::*;
use storage_primitives::EndAction;

#[test]
fn extend_agreement_works() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 100);
        let agreement_before = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();

        // Extend by 50 blocks
        assert_ok!(StorageProvider::extend_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            50,
            10000 // generous max_payment
        ));

        let agreement_after = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        // New expires_at = current_block + additional_duration
        // Current block is 0, so new expires_at = 0 + 50 = 50
        assert!(agreement_after.expires_at > agreement_before.started_at);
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
fn extend_agreement_fails_duration_too_short() {
    new_test_ext().execute_with(|| {
        register_provider_with_settings(
            2,
            200,
            ProviderSettings {
                min_duration: 50,
                max_duration: 1000,
                accepting_primary: true,
                accepting_extensions: true,
                ..Default::default()
            },
        );
        let bucket_id = setup_agreement(2, 1, 50, 100);

        assert_noop!(
            StorageProvider::extend_agreement(
                RuntimeOrigin::signed(1),
                bucket_id,
                2,
                10, // below min_duration of 50
                10000
            ),
            Error::<Test>::DurationTooShort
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

        // additional payment = price_per_byte(1) * additional_bytes(20) * remaining
        // remaining ~ 100, so payment ~ 2000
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
