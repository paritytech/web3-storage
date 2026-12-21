// SPDX-License-Identifier: Apache-2.0

//! Funds are held under a [`HoldReason`], not reserved: each claim on an
//! account is tagged and individually addressable.

use super::*;

#[test]
fn provider_stake_is_held_under_its_own_reason() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);

        assert_eq!(held(HoldReason::ProviderStake, 2), 200);
        // The other hold reasons do not include the stake.
        assert_eq!(held(HoldReason::AgreementPayment, 2), 0);
        assert_eq!(held(HoldReason::ChallengeDeposit, 2), 0);
        assert_eq!(held(HoldReason::StorageDeposit, 2), 10);
        // The holds add up to `reserved_balance`, so code that reads it
        // (explorers, other pallets) sees the same total.
        assert_eq!(Balances::reserved_balance(2), 210);
    });
}

#[test]
fn the_three_claims_coexist_on_one_account() {
    new_test_ext().execute_with(|| {
        // Account 2 is a registered provider and the owner of an agreement
        // with provider 4. Stake, escrow and storage deposit each use a
        // separate hold reason.
        register_provider(2, 200);
        priced_provider(4, 200);
        let bucket_id = setup_agreement(4, 2, 50, 100);
        let agreement = StorageAgreements::<Test>::get(bucket_id, 4).unwrap();

        assert_eq!(held(HoldReason::ProviderStake, 2), 200);
        assert_eq!(
            held(HoldReason::AgreementPayment, 2),
            agreement.payment_locked
        );
        assert_eq!(
            Balances::reserved_balance(2),
            200 + agreement.payment_locked + held(HoldReason::StorageDeposit, 2)
        );
    });
}

#[test]
fn releasing_stake_cannot_eat_into_escrow() {
    new_test_ext().execute_with(|| {
        // Account 2 has both stake and escrow on hold. Releasing more stake
        // than exists must fail and must not take funds from the escrow.
        register_provider(2, 200);
        priced_provider(4, 200);
        let bucket_id = setup_agreement(4, 2, 50, 100);
        let escrow = StorageAgreements::<Test>::get(bucket_id, 4)
            .unwrap()
            .payment_locked;
        assert!(escrow > 0, "test needs a non-zero escrow to be meaningful");

        assert!(
            StorageProvider::release_stake(&2, 200 + escrow).is_err(),
            "over-release must fail, not spill into the neighbouring hold"
        );
        assert_eq!(held(HoldReason::AgreementPayment, 2), escrow);
    });
}

#[test]
fn slashing_stake_leaves_escrow_and_deposits_untouched() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        priced_provider(4, 200);
        let bucket_id = setup_agreement(4, 2, 50, 100);
        let escrow = StorageAgreements::<Test>::get(bucket_id, 4)
            .unwrap()
            .payment_locked;

        // Slashing targets the ProviderStake hold specifically.
        let slashed = StorageProvider::slash_stake(&2, 200);

        assert_eq!(slashed, 200);
        assert_eq!(held(HoldReason::ProviderStake, 2), 0);
        assert_eq!(
            held(HoldReason::AgreementPayment, 2),
            escrow,
            "a slash must not touch the account's escrowed storage fees"
        );
    });
}

#[test]
fn challenge_deposit_is_held_and_released_under_its_own_reason() {
    new_test_ext().execute_with(|| {
        register_provider(3, 200);

        assert_ok!(StorageProvider::hold_challenge_deposit(&3, 100));
        assert_eq!(held(HoldReason::ChallengeDeposit, 3), 100);
        assert_eq!(
            held(HoldReason::ProviderStake, 3),
            200,
            "the deposit must not be confused with this account's collateral"
        );

        StorageProvider::release_challenge_deposit(&3, 100);
        assert_eq!(held(HoldReason::ChallengeDeposit, 3), 0);
        assert_eq!(held(HoldReason::ProviderStake, 3), 200);
    });
}

#[test]
fn settling_an_agreement_clears_the_escrow_hold() {
    new_test_ext().execute_with(|| {
        priced_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 100);
        let escrow = StorageAgreements::<Test>::get(bucket_id, 2)
            .unwrap()
            .payment_locked;
        assert!(escrow > 0);
        assert_eq!(held(HoldReason::AgreementPayment, 1), escrow);

        let provider_before = Balances::free_balance(2);
        run_to_block(101);
        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            storage_primitives::EndAction::Pay,
        ));

        assert_eq!(
            held(HoldReason::AgreementPayment, 1),
            0,
            "settlement must leave nothing stranded on hold"
        );
        assert_eq!(Balances::free_balance(2), provider_before + escrow);
    });
}

#[test]
fn third_party_extension_escrows_on_the_owner() {
    new_test_ext().execute_with(|| {
        // Any account can extend while the price has not risen. Here account 5
        // extends account 1's agreement. The escrow must go on the owner,
        // because settlement pays out from the owner. Escrow on the payer
        // would put `payment_locked` and the hold on two different accounts,
        // and settlement would find no funds on the owner.
        priced_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 100);
        let before = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        let payer_free_before = Balances::free_balance(5);

        assert_ok!(StorageProvider::extend_agreement(
            RuntimeOrigin::signed(5),
            bucket_id,
            2,
            50,
            10_000,
        ));

        let after = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        let added = after.payment_locked - before.payment_locked;
        assert!(added > 0, "extension should have escrowed something");
        assert_eq!(
            held(HoldReason::AgreementPayment, 1),
            after.payment_locked,
            "the whole escrow is held on the owner, matching payment_locked"
        );
        assert_eq!(held(HoldReason::AgreementPayment, 5), 0);
        assert_eq!(Balances::free_balance(5), payer_free_before - added);

        // try_state passes, and settlement pays out the full escrow.
        assert_ok!(StorageProvider::do_try_state());
        let provider_before = Balances::free_balance(2);
        // The settlement window starts at the extended expiry.
        run_to_block(after.expires_at + 1);
        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            storage_primitives::EndAction::Pay,
        ));
        assert_eq!(held(HoldReason::AgreementPayment, 1), 0);
        assert_eq!(
            Balances::free_balance(2),
            provider_before + after.payment_locked
        );
    });
}

#[test]
fn try_state_catches_bookkeeping_with_no_funds_behind_it() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        assert_ok!(StorageProvider::do_try_state());

        // Raise the recorded stake without adding to the hold. A single
        // `reserved` total could not detect this mismatch.
        Providers::<Test>::mutate(2, |maybe_provider| {
            if let Some(info) = maybe_provider {
                info.stake = 500;
            }
        });

        assert!(StorageProvider::do_try_state().is_err());
    });
}

/// Escrow shape shared by the release-path tests: a replica agreement whose
/// hold on the owner is the storage fee plus a 100-unit sync balance. Returns
/// `(bucket_id, fee)`.
fn setup_replica_escrow() -> (u64, u64) {
    replica_provider(2, 200);
    let bucket_id = create_bucket(1, 1);
    setup_replica_agreement(
        2,
        1,
        bucket_id,
        50,
        100,
        storage_primitives::ReplicaTerms {
            sync_balance: 100,
            min_sync_interval: 10,
            sync_price: 10,
        },
    );
    let fee = StorageAgreements::<Test>::get(bucket_id, 2)
        .unwrap()
        .payment_locked;
    assert!(fee > 0, "test needs a non-zero fee to be meaningful");
    assert_eq!(held(HoldReason::AgreementPayment, 1), fee + 100);
    (bucket_id, fee)
}

#[test]
fn ending_a_replica_agreement_releases_the_unspent_sync_balance() {
    new_test_ext().execute_with(|| {
        let (bucket_id, _fee) = setup_replica_escrow();
        let owner_free = Balances::free_balance(1);
        let owner_deposits = held(HoldReason::StorageDeposit, 1);

        run_to_block(101);
        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            storage_primitives::EndAction::Pay,
        ));

        assert_eq!(
            held(HoldReason::AgreementPayment, 1),
            0,
            "the unspent sync balance must not stay stranded on hold"
        );
        // The provider earned the fee out of escrow; the sync balance and the
        // agreement's storage deposit returned to the owner.
        let released_deposit = owner_deposits - held(HoldReason::StorageDeposit, 1);
        assert_eq!(released_deposit, 10);
        assert_eq!(
            Balances::free_balance(1),
            owner_free + 100 + released_deposit
        );
        assert_ok!(StorageProvider::do_try_state());
    });
}

/// After the settlement window any account settles a replica agreement with
/// `claim_expired_agreement`: the fee goes to the provider, the unspent sync
/// balance and the storage deposit return to the owner, and the caller
/// receives nothing.
#[test]
fn claiming_a_replica_agreement_pays_the_fee_and_releases_the_sync_balance() {
    new_test_ext().execute_with(|| {
        let (bucket_id, fee) = setup_replica_escrow();
        let owner_free = Balances::free_balance(1);
        let owner_deposits = held(HoldReason::StorageDeposit, 1);
        let provider_free = Balances::free_balance(2);
        let caller_free = Balances::free_balance(5);

        let expires_at = StorageAgreements::<Test>::get(bucket_id, 2)
            .unwrap()
            .expires_at;
        // SettlementTimeout is 50.
        run_to_block(expires_at + 51);
        assert_ok!(StorageProvider::claim_expired_agreement(
            RuntimeOrigin::signed(5),
            bucket_id,
            2,
        ));

        assert_eq!(held(HoldReason::AgreementPayment, 1), 0);
        assert_eq!(Balances::free_balance(2), provider_free + fee);
        let released_deposit = owner_deposits - held(HoldReason::StorageDeposit, 1);
        assert_eq!(released_deposit, 10);
        assert_eq!(
            Balances::free_balance(1),
            owner_free + 100 + released_deposit
        );
        assert_eq!(Balances::free_balance(5), caller_free);
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn extend_after_top_up_keeps_other_agreements_escrow() {
    new_test_ext().execute_with(|| {
        // Owner 1's two escrows share one AgreementPayment hold.
        priced_provider(2, 200);
        priced_provider(3, 200);
        let bucket_a = setup_agreement(2, 1, 20, 100);
        let bucket_b = setup_agreement(3, 1, 20, 100);
        let locked_b = StorageAgreements::<Test>::get(bucket_b, 3)
            .unwrap()
            .payment_locked;

        // The top-up payment covers blocks 60..100. The extension below pays
        // the provider a share of payment_locked computed over blocks 0..100.
        // A top-up of 3 bytes makes `payment_locked × 99 / 100` a non-integer,
        // so the test also checks that the share rounds down.
        run_to_block(60);
        assert_ok!(StorageProvider::top_up_agreement(
            RuntimeOrigin::signed(1),
            bucket_a,
            2,
            3,
            10_000,
        ));
        let locked_a = StorageAgreements::<Test>::get(bucket_a, 2)
            .unwrap()
            .payment_locked;

        run_to_block(99);
        let provider_free_before = Balances::free_balance(2);
        assert_ok!(StorageProvider::extend_agreement(
            RuntimeOrigin::signed(1),
            bucket_a,
            2,
            50,
            10_000,
        ));

        // The provider earned 99/100 of agreement A's payment_locked, rounded
        // down (2120 * 99 / 100 = 2098.8).
        assert_eq!(
            Balances::free_balance(2),
            provider_free_before + locked_a * 99 / 100
        );
        // The hold still equals A's payment_locked plus B's unchanged escrow.
        let after = StorageAgreements::<Test>::get(bucket_a, 2).unwrap();
        assert_eq!(
            held(HoldReason::AgreementPayment, 1),
            after.payment_locked + locked_b
        );
        assert_ok!(StorageProvider::do_try_state());
    });
}
