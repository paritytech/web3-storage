// SPDX-License-Identifier: Apache-2.0

use super::*;
use sp_core::Pair as _;

#[test]
fn create_bucket_with_primary_works() {
    new_test_ext().execute_with(|| {
        run_to_block(1);
        register_provider(2, 200);

        let (terms, sig) = signed_primary_terms(2, 1, BucketTarget::New, 100, 100);
        assert_ok!(StorageProvider::create_bucket_with_primary(
            RuntimeOrigin::signed(1),
            2,
            terms,
            sig,
            storage_primitives::Visibility::Public
        ));

        // Bucket created with owner as sole admin and provider as the
        // single primary.
        let bucket = Buckets::<Test>::get(0).unwrap();
        assert_eq!(bucket.member_count, 1);
        assert_eq!(bucket.admin_count, 1);
        assert_eq!(BucketMembers::<Test>::get(0, 1).unwrap().role, Role::Admin);
        assert_eq!(bucket.primary_providers.to_vec(), vec![2]);

        // Agreement opened at the signed terms.
        let agreement = StorageAgreements::<Test>::get(0, 2).unwrap();
        assert_eq!(agreement.owner, 1);
        assert_eq!(agreement.max_bytes, 100);
        assert!(matches!(agreement.role, ProviderRole::Primary));

        // Provider stats updated.
        let provider = Providers::<Test>::get(2).unwrap();
        assert_eq!(provider.committed_bytes, 100);
        assert_eq!(provider.stats.agreements_total, 1);

        // Event order: BucketCreated, ProviderAddedToBucket,
        // StorageAgreementEstablished.
        let created = event_position(|e| matches!(e, Event::BucketCreated { bucket_id: 0, .. }));
        let added =
            event_position(|e| matches!(e, Event::ProviderAddedToBucket { bucket_id: 0, .. }));
        let established = event_position(|e| {
            matches!(e, Event::StorageAgreementEstablished { bucket_id: 0, .. })
        });
        assert!(created < added && added < established);
    });
}

#[test]
fn create_bucket_with_primary_reserves_payment() {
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

        let balance_before = Balances::free_balance(1);

        // payment = price_per_byte(1) * max_bytes(100) * duration(10) = 1000
        let (terms, sig) = signed_primary_terms(2, 1, BucketTarget::New, 100, 10);
        assert_ok!(StorageProvider::create_bucket_with_primary(
            RuntimeOrigin::signed(1),
            2,
            terms,
            sig,
            storage_primitives::Visibility::Public
        ));

        assert_eq!(
            Balances::free_balance(1),
            balance_before - 1000 - held(HoldReason::StorageDeposit, 1)
        );
        let agreement = StorageAgreements::<Test>::get(0, 2).unwrap();
        assert_eq!(agreement.payment_locked, 1000);
    });
}

/// At a zero price only the deposit makes an agreement cost anything to keep,
/// so it applies at any price and returns on settlement.
#[test]
fn agreement_record_holds_a_storage_deposit_even_at_zero_price() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 100);
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        assert_eq!(agreement.payment_locked, 0);

        // Bucket, founding member and agreement: one deposit each.
        assert_eq!(held(HoldReason::StorageDeposit, 1), 30);

        run_to_block(101);
        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            storage_primitives::EndAction::Pay,
        ));

        assert_eq!(held(HoldReason::StorageDeposit, 1), 20);
    });
}

#[test]
fn create_bucket_with_primary_fails_for_wrong_owner() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);

        // Terms signed for owner 1, redeemed by account 3.
        let (terms, sig) = signed_primary_terms(2, 1, BucketTarget::New, 100, 100);
        assert_noop!(
            StorageProvider::create_bucket_with_primary(
                RuntimeOrigin::signed(3),
                2,
                terms,
                sig,
                storage_primitives::Visibility::Public
            ),
            Error::<Test>::TermsOwnerMismatch
        );
    });
}

#[test]
fn create_bucket_with_primary_fails_with_bucket_bound_terms() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);

        // `create_bucket_with_primary` only redeems `BucketTarget::New`.
        let pair = provider_signer(2);
        let terms = primary_terms(1, BucketTarget::Existing(0), 100, 100, 0);
        let sig = sign_terms(&pair, &terms);

        assert_noop!(
            StorageProvider::create_bucket_with_primary(
                RuntimeOrigin::signed(1),
                2,
                terms,
                sig,
                storage_primitives::Visibility::Public
            ),
            Error::<Test>::TermsBucketMismatch
        );
    });
}

#[test]
fn create_bucket_with_primary_fails_when_terms_expired() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        run_to_block(10);

        let pair = provider_signer(2);
        let mut terms = primary_terms(1, BucketTarget::New, 100, 100, 0);
        terms.valid_until = 5; // already past at block 10
        let sig = sign_terms(&pair, &terms);

        assert_noop!(
            StorageProvider::create_bucket_with_primary(
                RuntimeOrigin::signed(1),
                2,
                terms,
                sig,
                storage_primitives::Visibility::Public
            ),
            Error::<Test>::TermsExpired
        );
    });
}

#[test]
fn create_bucket_with_primary_fails_with_invalid_signature() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);

        // Stamp the provider's real key, then sign with a different key.
        provider_signer(2);
        let wrong_pair = sp_core::sr25519::Pair::from_seed(&[99u8; 32]);
        let terms = primary_terms(1, BucketTarget::New, 100, 100, 0);
        let sig = sign_terms(&wrong_pair, &terms);

        assert_noop!(
            StorageProvider::create_bucket_with_primary(
                RuntimeOrigin::signed(1),
                2,
                terms,
                sig,
                storage_primitives::Visibility::Public
            ),
            Error::<Test>::InvalidProviderSignature
        );
    });
}

#[test]
fn create_bucket_with_primary_fails_on_nonce_replay() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);

        let (terms, sig) = signed_primary_terms(2, 1, BucketTarget::New, 50, 100);
        assert_ok!(StorageProvider::create_bucket_with_primary(
            RuntimeOrigin::signed(1),
            2,
            terms.clone(),
            sig.clone(),
            storage_primitives::Visibility::Public
        ));

        // Redeeming the exact same quote again is a replay.
        assert_noop!(
            StorageProvider::create_bucket_with_primary(
                RuntimeOrigin::signed(1),
                2,
                terms,
                sig,
                storage_primitives::Visibility::Public
            ),
            Error::<Test>::NonceMismatch
        );
    });
}

#[test]
fn create_bucket_with_primary_fails_provider_not_found() {
    new_test_ext().execute_with(|| {
        let terms = primary_terms(1, BucketTarget::New, 50, 100, 0);
        assert_noop!(
            StorageProvider::create_bucket_with_primary(
                RuntimeOrigin::signed(1),
                99, // not registered
                terms,
                sp_runtime::MultiSignature::Sr25519([0u8; 64].into()),
                storage_primitives::Visibility::Public,
            ),
            Error::<Test>::ProviderNotFound
        );
    });
}

#[test]
fn create_bucket_with_primary_fails_not_accepting_primary() {
    new_test_ext().execute_with(|| {
        register_provider_with_settings(
            2,
            200,
            ProviderSettings {
                accepting_primary: false,
                ..Default::default()
            },
        );

        // The acceptance check runs after the owner's nonce counter
        // advances, so `assert_err!`, not `assert_noop!`. The call writes no
        // bucket state on rejection.
        let (terms, sig) = signed_primary_terms(2, 1, BucketTarget::New, 50, 100);
        assert_err!(
            StorageProvider::create_bucket_with_primary(
                RuntimeOrigin::signed(1),
                2,
                terms,
                sig,
                storage_primitives::Visibility::Public
            ),
            Error::<Test>::ProviderNotAcceptingPrimary
        );
        assert_eq!(NextBucketId::<Test>::get(), 0);
        assert!(!MemberBuckets::<Test>::contains_key(1, 0));
    });
}

#[test]
fn create_bucket_with_primary_fails_duration_too_long() {
    new_test_ext().execute_with(|| {
        register_provider_with_settings(
            2,
            200,
            ProviderSettings {
                max_duration: 50,
                accepting_primary: true,
                ..Default::default()
            },
        );

        let (terms, sig) = signed_primary_terms(2, 1, BucketTarget::New, 50, 100); // exceeds max_duration
        assert_err!(
            StorageProvider::create_bucket_with_primary(
                RuntimeOrigin::signed(1),
                2,
                terms,
                sig,
                storage_primitives::Visibility::Public
            ),
            Error::<Test>::DurationTooLong
        );
    });
}

#[test]
fn create_bucket_with_primary_fails_insufficient_stake() {
    new_test_ext().execute_with(|| {
        // Stake of 200 only covers 200 bytes (MinStakePerByte = 1).
        register_provider(2, 200);

        let (terms, sig) = signed_primary_terms(2, 1, BucketTarget::New, 300, 100);
        assert_err!(
            StorageProvider::create_bucket_with_primary(
                RuntimeOrigin::signed(1),
                2,
                terms,
                sig,
                storage_primitives::Visibility::Public
            ),
            Error::<Test>::InsufficientStakeForBytes
        );
    });
}

#[test]
fn create_bucket_with_primary_fails_when_terms_validity_too_long() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);

        // valid_until one block past the cap (now=0, cap = 0 + RequestTimeout(50) = 50)
        let pair = provider_signer(2);
        let mut terms = primary_terms(1, BucketTarget::New, 50, 100, 0);
        terms.valid_until = 51;
        let sig = sign_terms(&pair, &terms);

        assert_noop!(
            StorageProvider::create_bucket_with_primary(
                RuntimeOrigin::signed(1),
                2,
                terms,
                sig,
                storage_primitives::Visibility::Public
            ),
            Error::<Test>::TermsValidityTooLong
        );
    });
}

#[test]
fn fresh_quote_with_consumed_nonce_is_rejected() {
    // A newly signed, unexpired quote still fails when its nonce is already
    // consumed: the nonce, not quote expiry, blocks the replay.
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        setup_agreement(2, 1, 50, 100);
        assert_eq!(AgreementNonces::<Test>::get(1), 1);

        let mut replay = primary_terms(1, BucketTarget::New, 50, 100, 0);
        replay.nonce = 0;
        let replay_sig = sign_terms(&provider_signer(2), &replay);
        assert_noop!(
            StorageProvider::create_bucket_with_primary(
                RuntimeOrigin::signed(1),
                2,
                replay,
                replay_sig,
                storage_primitives::Visibility::Public
            ),
            Error::<Test>::NonceMismatch
        );
    });
}

#[test]
fn future_nonce_is_rejected() {
    // The nonce must equal the next expected value; skipping ahead fails.
    new_test_ext().execute_with(|| {
        register_provider(2, 200);

        let mut terms = primary_terms(1, BucketTarget::New, 50, 100, 0);
        terms.nonce = AgreementNonces::<Test>::get(1) + 1;
        let sig = sign_terms(&provider_signer(2), &terms);
        assert_noop!(
            StorageProvider::create_bucket_with_primary(
                RuntimeOrigin::signed(1),
                2,
                terms,
                sig,
                storage_primitives::Visibility::Public
            ),
            Error::<Test>::NonceMismatch
        );
    });
}

#[test]
fn owner_nonces_are_independent() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        setup_agreement(2, 1, 50, 100);
        setup_agreement(2, 1, 50, 100);

        // Owner 3 still starts at 0.
        let (terms, _) = signed_primary_terms(2, 3, BucketTarget::New, 50, 100);
        assert_eq!(terms.nonce, 0);
        setup_agreement(2, 3, 50, 100);

        assert_eq!(AgreementNonces::<Test>::get(1), 2);
        assert_eq!(AgreementNonces::<Test>::get(3), 1);
    });
}

#[test]
fn early_terminated_agreement_nonce_not_reusable() {
    // Regression guard: ending an agreement early does not roll back the
    // owner's agreement nonce, so the original quote cannot be replayed
    // afterwards.
    new_test_ext().execute_with(|| {
        register_provider(2, 200);

        let (terms, sig) = signed_primary_terms(2, 1, BucketTarget::New, 50, 100);

        // Redeem the quote — the owner's nonce advances past it.
        assert_ok!(StorageProvider::create_bucket_with_primary(
            RuntimeOrigin::signed(1),
            2,
            terms.clone(),
            sig.clone(),
            storage_primitives::Visibility::Public
        ));

        // Admin (owner = 1) early-terminates before the agreement expires.
        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            0, // bucket_id
            2,
            storage_primitives::EndAction::Pay,
        ));

        // The nonce is not rolled back; the same quote cannot be redeemed again.
        assert_noop!(
            StorageProvider::create_bucket_with_primary(
                RuntimeOrigin::signed(1),
                2,
                terms,
                sig,
                storage_primitives::Visibility::Public
            ),
            Error::<Test>::NonceMismatch
        );
    });
}

#[test]
fn owner_with_a_paid_agreement_keeps_its_agreement_nonce() {
    new_test_ext().execute_with(|| {
        priced_provider(2, 200);
        setup_agreement(2, 1, 50, 100);
        assert!(held(HoldReason::AgreementPayment, 1) > 0);

        // The hold keeps the account alive, so it cannot be reaped.
        assert_noop!(
            Balances::transfer_allow_death(RuntimeOrigin::signed(1), 9, Balances::free_balance(1)),
            sp_runtime::TokenError::Frozen
        );
        assert!(System::account_exists(&1));
        assert_eq!(AgreementNonces::<Test>::get(1), 1);
    });
}

#[test]
fn reaped_owner_restarts_at_nonce_zero() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 100);

        release_owner_records(1, bucket_id, 2);
        reap(1);
        refund(1);

        let (terms, sig) = signed_primary_terms(2, 1, BucketTarget::New, 50, 100);
        assert_eq!(terms.nonce, 0);
        assert_ok!(StorageProvider::create_bucket_with_primary(
            RuntimeOrigin::signed(1),
            2,
            terms,
            sig,
            storage_primitives::Visibility::Public
        ));
        assert_eq!(AgreementNonces::<Test>::get(1), 1);
    });
}

#[test]
fn quote_redeemed_before_a_reap_expires_within_request_timeout() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let (terms, sig) = signed_primary_terms(2, 1, BucketTarget::New, 50, 100);
        assert_ok!(StorageProvider::create_bucket_with_primary(
            RuntimeOrigin::signed(1),
            2,
            terms.clone(),
            sig.clone(),
            storage_primitives::Visibility::Public
        ));

        release_owner_records(1, 0, 2);
        reap(1);
        refund(1);

        // Once the quote's `valid_until` has passed, the reset nonce no
        // longer lets the owner redeem it again.
        run_to_block(terms.valid_until + 1);
        assert_noop!(
            StorageProvider::create_bucket_with_primary(
                RuntimeOrigin::signed(1),
                2,
                terms,
                sig,
                storage_primitives::Visibility::Public
            ),
            Error::<Test>::TermsExpired
        );
    });
}

/// A bucket created without a primary gives id 0 to its first agreement.
#[test]
fn first_agreement_of_a_bucket_without_primary_gets_id_zero() {
    use storage_primitives::AgreementId;

    new_test_ext().execute_with(|| {
        run_to_block(1);
        register_provider(3, 200);
        let bucket_id = crate::NextBucketId::<Test>::get();
        assert_ok!(StorageProvider::create_bucket(
            RuntimeOrigin::signed(1),
            1,
            storage_primitives::Visibility::Private
        ));
        assert_eq!(
            Buckets::<Test>::get(bucket_id).unwrap().next_agreement_id,
            AgreementId(0)
        );

        setup_added_primary(3, 1, bucket_id, 50, 100);
        assert_eq!(agreement_id_of(3, bucket_id), AgreementId(0));
        assert_eq!(
            Buckets::<Test>::get(bucket_id).unwrap().next_agreement_id,
            AgreementId(1)
        );
    });
}

/// Agreement ids count up within a bucket, the events report them, and a
/// later agreement never gets the id of an ended one.
#[test]
fn agreement_ids_are_unique_within_a_bucket() {
    use storage_primitives::{agreement_term::ReplicaTerms, AgreementId};

    new_test_ext().execute_with(|| {
        run_to_block(1);
        register_provider(2, 200);
        register_provider(3, 200);
        register_provider_with_settings(
            4,
            200,
            ProviderSettings {
                replica_sync_price: Some(10),
                ..Default::default()
            },
        );
        let bucket_id = setup_agreement(2, 1, 50, 100);
        setup_added_primary(3, 1, bucket_id, 50, 100);
        setup_replica_agreement(
            4,
            1,
            bucket_id,
            50,
            100,
            ReplicaTerms {
                sync_balance: 100,
                min_sync_interval: 10,
                sync_price: 10,
            },
        );
        assert_eq!(agreement_id_of(2, bucket_id), AgreementId(0));
        assert_eq!(agreement_id_of(3, bucket_id), AgreementId(1));
        assert_eq!(agreement_id_of(4, bucket_id), AgreementId(2));

        // Provider 3 leaves and joins again: a new id, not 1.
        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            3,
            storage_primitives::EndAction::Pay
        ));
        setup_added_primary(3, 1, bucket_id, 50, 100);
        assert_eq!(agreement_id_of(3, bucket_id), AgreementId(3));
        assert_eq!(
            Buckets::<Test>::get(bucket_id).unwrap().next_agreement_id,
            AgreementId(4)
        );

        // Each bucket counts from 0.
        let other = setup_agreement(2, 1, 50, 100);
        assert_eq!(agreement_id_of(2, other), AgreementId(0));

        let payment_locked = StorageAgreements::<Test>::get(bucket_id, 3)
            .unwrap()
            .payment_locked;
        event_position(|e| {
            matches!(
                e,
                Event::StorageAgreementEstablished {
                    bucket_id: b,
                    agreement_id: AgreementId(3),
                    provider: 3,
                    payment_locked: p,
                    ..
                } if *b == bucket_id && *p == payment_locked
            )
        });
        event_position(|e| {
            matches!(
                e,
                Event::ReplicaAgreementEstablished {
                    bucket_id: b,
                    agreement_id: AgreementId(2),
                    provider: 4,
                    ..
                } if *b == bucket_id
            )
        });
    });
}

/// The counter does not wrap: a bucket that used every id accepts no further
/// agreement.
#[test]
fn agreement_id_counter_does_not_wrap() {
    use storage_primitives::AgreementId;

    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = create_bucket(1, 1);
        Buckets::<Test>::mutate(bucket_id, |bucket| {
            bucket.as_mut().unwrap().next_agreement_id = AgreementId(u32::MAX);
        });

        let (terms, sig) = signed_primary_terms(2, 1, BucketTarget::Existing(bucket_id), 50, 100);
        assert_noop!(
            StorageProvider::add_primary_provider(
                RuntimeOrigin::signed(1),
                bucket_id,
                2,
                terms,
                sig
            ),
            Error::<Test>::ArithmeticOverflow
        );

        register_provider_with_settings(
            4,
            200,
            ProviderSettings {
                replica_sync_price: Some(10),
                ..Default::default()
            },
        );
        let (terms, sig) = signed_replica_terms(4, 1, bucket_id, 50, 100, replica_params());
        assert_noop!(
            StorageProvider::add_replica_provider(
                RuntimeOrigin::signed(1),
                bucket_id,
                4,
                terms.clone(),
                sig.clone()
            ),
            Error::<Test>::ArithmeticOverflow
        );

        // The same call passes with one id left, so the error above comes
        // from the counter.
        Buckets::<Test>::mutate(bucket_id, |bucket| {
            bucket.as_mut().unwrap().next_agreement_id = AgreementId(u32::MAX - 1);
        });
        assert_ok!(StorageProvider::add_replica_provider(
            RuntimeOrigin::signed(1),
            bucket_id,
            4,
            terms,
            sig
        ));
    });
}
