// SPDX-License-Identifier: Apache-2.0

use super::*;
use frame_support::traits::fungible::InspectHold;

#[test]
fn register_provider_works() {
    new_test_ext().execute_with(|| {
        let multiaddr = b"/ip4/127.0.0.1/tcp/3000".to_vec();

        assert_ok!(StorageProvider::register_provider(
            RuntimeOrigin::signed(1),
            multiaddr.clone().try_into().unwrap(),
            test_public_key(),
            200
        ));

        let provider = Providers::<Test>::get(1).unwrap();
        assert_eq!(provider.stake, 200);
        assert_eq!(provider.multiaddr.to_vec(), multiaddr);
        assert_eq!(provider.committed_bytes, 0);
    });
}

#[test]
fn register_provider_fails_with_insufficient_stake() {
    new_test_ext().execute_with(|| {
        let multiaddr = b"/ip4/127.0.0.1/tcp/3000".to_vec();

        assert_noop!(
            StorageProvider::register_provider(
                RuntimeOrigin::signed(1),
                multiaddr.try_into().unwrap(),
                test_public_key(),
                50 // Below minimum of 100
            ),
            Error::<Test>::InsufficientStake
        );
    });
}

#[test]
fn register_provider_fails_if_already_registered() {
    new_test_ext().execute_with(|| {
        let multiaddr = b"/ip4/127.0.0.1/tcp/3000".to_vec();

        assert_ok!(StorageProvider::register_provider(
            RuntimeOrigin::signed(1),
            multiaddr.clone().try_into().unwrap(),
            test_public_key(),
            200
        ));

        assert_noop!(
            StorageProvider::register_provider(
                RuntimeOrigin::signed(1),
                multiaddr.try_into().unwrap(),
                test_public_key(),
                200
            ),
            Error::<Test>::ProviderAlreadyRegistered
        );
    });
}

#[test]
fn add_stake_works() {
    new_test_ext().execute_with(|| {
        let multiaddr = b"/ip4/127.0.0.1/tcp/3000".to_vec();

        assert_ok!(StorageProvider::register_provider(
            RuntimeOrigin::signed(1),
            multiaddr.try_into().unwrap(),
            test_public_key(),
            200
        ));

        assert_ok!(StorageProvider::add_stake(RuntimeOrigin::signed(1), 100));

        let provider = Providers::<Test>::get(1).unwrap();
        assert_eq!(provider.stake, 300);
    });
}

#[test]
fn add_stake_fails_if_not_registered() {
    new_test_ext().execute_with(|| {
        assert_noop!(
            StorageProvider::add_stake(RuntimeOrigin::signed(1), 100),
            Error::<Test>::ProviderNotFound
        );
    });
}

#[test]
fn deregister_provider_removes_provider_in_one_step() {
    new_test_ext().execute_with(|| {
        System::set_block_number(1);
        let multiaddr = b"/ip4/127.0.0.1/tcp/3000".to_vec();
        assert_ok!(StorageProvider::register_provider(
            RuntimeOrigin::signed(1),
            multiaddr.try_into().unwrap(),
            test_public_key(),
            200
        ));
        let free_before = Balances::free_balance(1);

        assert_ok!(StorageProvider::deregister_provider(RuntimeOrigin::signed(
            1
        )));

        assert!(Providers::<Test>::get(1).is_none());
        assert_eq!(Balances::free_balance(1), free_before + 210);
        assert_eq!(
            Balances::balance_on_hold(&HoldReason::ProviderStake.into(), &1),
            0
        );
        assert_eq!(
            Balances::balance_on_hold(&HoldReason::StorageDeposit.into(), &1),
            0
        );
        System::assert_last_event(
            Event::<Test>::ProviderDeregistered {
                provider: 1,
                stake_returned: 200,
            }
            .into(),
        );
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn deregister_provider_fails_for_unknown_provider() {
    new_test_ext().execute_with(|| {
        assert_noop!(
            StorageProvider::deregister_provider(RuntimeOrigin::signed(1)),
            Error::<Test>::ProviderNotFound
        );
    });
}

#[test]
fn deregister_provider_fails_with_active_agreements() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);

        // Create agreement (max_bytes = 100 fits within stake of 200)
        setup_agreement(2, 1, 100, 100);

        // Try to deregister
        assert_noop!(
            StorageProvider::deregister_provider(RuntimeOrigin::signed(2)),
            Error::<Test>::ProviderHasActiveAgreements
        );
    });
}

#[test]
fn update_provider_settings_works() {
    new_test_ext().execute_with(|| {
        let multiaddr = b"/ip4/127.0.0.1/tcp/3000".to_vec();

        assert_ok!(StorageProvider::register_provider(
            RuntimeOrigin::signed(1),
            multiaddr.try_into().unwrap(),
            test_public_key(),
            200
        ));

        let new_settings = ProviderSettings {
            min_duration: 10u64,
            max_duration: 1000u64,
            price_per_byte: 5u64,
            accepting_primary: true,
            replica_sync_price: Some(10u64),
            accepting_extensions: true,
            max_capacity: 0, // Unlimited
            min_agreement_bytes: 0,
        };

        assert_ok!(StorageProvider::update_provider_settings(
            RuntimeOrigin::signed(1),
            new_settings.clone()
        ));

        let provider = Providers::<Test>::get(1).unwrap();
        assert_eq!(provider.settings.price_per_byte, 5);
        assert_eq!(provider.settings.replica_sync_price, Some(10));
        assert_eq!(provider.settings.max_capacity, 0);
    });
}

#[test]
fn update_provider_settings_with_max_capacity_works() {
    new_test_ext().execute_with(|| {
        let multiaddr = b"/ip4/127.0.0.1/tcp/3000".to_vec();

        // Register with enough stake for 10000 bytes (stake >= bytes * MinStakePerByte)
        // MinStakePerByte = 1 in mock, so stake of 200 covers 200 bytes
        assert_ok!(StorageProvider::register_provider(
            RuntimeOrigin::signed(1),
            multiaddr.try_into().unwrap(),
            test_public_key(),
            200
        ));

        let new_settings = ProviderSettings {
            min_duration: 10u64,
            max_duration: 1000u64,
            price_per_byte: 5u64,
            accepting_primary: true,
            replica_sync_price: None,
            accepting_extensions: true,
            max_capacity: 200, // Up to 200 bytes (within stake limit)
            min_agreement_bytes: 0,
        };

        assert_ok!(StorageProvider::update_provider_settings(
            RuntimeOrigin::signed(1),
            new_settings.clone()
        ));

        let provider = Providers::<Test>::get(1).unwrap();
        assert_eq!(provider.settings.max_capacity, 200);
    });
}

#[test]
fn update_provider_settings_fails_with_capacity_below_committed() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);

        // Create agreement for 100 bytes
        setup_agreement(2, 1, 100, 100);

        // Try to set max_capacity below committed_bytes
        let new_settings = ProviderSettings {
            min_duration: 10u64,
            max_duration: 1000u64,
            price_per_byte: 5u64,
            accepting_primary: true,
            replica_sync_price: None,
            accepting_extensions: true,
            max_capacity: 50, // Below committed 100 bytes
            min_agreement_bytes: 0,
        };

        assert_noop!(
            StorageProvider::update_provider_settings(RuntimeOrigin::signed(2), new_settings),
            Error::<Test>::CapacityBelowCommitted
        );
    });
}

#[test]
fn update_provider_settings_fails_with_insufficient_stake_for_capacity() {
    new_test_ext().execute_with(|| {
        let multiaddr = b"/ip4/127.0.0.1/tcp/3000".to_vec();

        // Register with stake of 200
        assert_ok!(StorageProvider::register_provider(
            RuntimeOrigin::signed(1),
            multiaddr.try_into().unwrap(),
            test_public_key(),
            200
        ));

        // Try to set capacity that requires more stake than available
        // MinStakePerByte = 1 in mock, so 200 stake only covers 200 bytes
        let new_settings = ProviderSettings {
            min_duration: 10u64,
            max_duration: 1000u64,
            price_per_byte: 5u64,
            accepting_primary: true,
            replica_sync_price: None,
            accepting_extensions: true,
            max_capacity: 1000, // Requires 1000 stake, but only have 200
            min_agreement_bytes: 0,
        };

        assert_noop!(
            StorageProvider::update_provider_settings(RuntimeOrigin::signed(1), new_settings),
            Error::<Test>::InsufficientStakeForCapacity
        );
    });
}

#[test]
fn update_provider_settings_fails_when_min_duration_above_max() {
    new_test_ext().execute_with(|| {
        let multiaddr = b"/ip4/127.0.0.1/tcp/3000".to_vec();

        assert_ok!(StorageProvider::register_provider(
            RuntimeOrigin::signed(1),
            multiaddr.try_into().unwrap(),
            test_public_key(),
            200
        ));

        // min_duration > max_duration would silently brick the provider
        // out of `find_matching_provider`; reject it at the entry point.
        let bad_settings = ProviderSettings {
            min_duration: 1000u64,
            max_duration: 10u64,
            price_per_byte: 5u64,
            accepting_primary: true,
            replica_sync_price: None,
            accepting_extensions: true,
            max_capacity: 0,
            min_agreement_bytes: 0,
        };

        assert_noop!(
            StorageProvider::update_provider_settings(RuntimeOrigin::signed(1), bad_settings),
            Error::<Test>::MinDurationExceedsMaxDuration
        );

        // Equal endpoints are allowed (single-duration providers).
        let edge_settings = ProviderSettings {
            min_duration: 100u64,
            max_duration: 100u64,
            price_per_byte: 5u64,
            accepting_primary: true,
            replica_sync_price: None,
            accepting_extensions: true,
            max_capacity: 0,
            min_agreement_bytes: 0,
        };
        assert_ok!(StorageProvider::update_provider_settings(
            RuntimeOrigin::signed(1),
            edge_settings
        ));
    });
}

#[test]
fn update_provider_settings_fails_when_min_agreement_bytes_above_max_capacity() {
    new_test_ext().execute_with(|| {
        register_provider(1, 200);

        let settings = |max_capacity, min_agreement_bytes| ProviderSettings {
            max_capacity,
            min_agreement_bytes,
            ..Default::default()
        };

        assert_noop!(
            StorageProvider::update_provider_settings(RuntimeOrigin::signed(1), settings(50, 51)),
            Error::<Test>::MinAgreementBytesExceedsMaxCapacity
        );

        // Equal to the capacity is allowed.
        assert_ok!(StorageProvider::update_provider_settings(
            RuntimeOrigin::signed(1),
            settings(50, 50)
        ));

        // Unlimited capacity accepts any minimum.
        assert_ok!(StorageProvider::update_provider_settings(
            RuntimeOrigin::signed(1),
            settings(0, 1_000_000)
        ));
        assert_eq!(
            Providers::<Test>::get(1)
                .unwrap()
                .settings
                .min_agreement_bytes,
            1_000_000
        );
    });
}

#[test]
fn update_provider_settings_emits_event_with_new_settings() {
    new_test_ext().execute_with(|| {
        // System events are only collected after block 0.
        frame_system::Pallet::<Test>::set_block_number(1);

        let multiaddr = b"/ip4/127.0.0.1/tcp/3000".to_vec();
        assert_ok!(StorageProvider::register_provider(
            RuntimeOrigin::signed(1),
            multiaddr.try_into().unwrap(),
            test_public_key(),
            200
        ));

        let new_settings = ProviderSettings {
            min_duration: 10u64,
            max_duration: 1000u64,
            price_per_byte: 5u64,
            accepting_primary: true,
            replica_sync_price: Some(10u64),
            accepting_extensions: true,
            max_capacity: 0,
            min_agreement_bytes: 0,
        };

        assert_ok!(StorageProvider::update_provider_settings(
            RuntimeOrigin::signed(1),
            new_settings.clone()
        ));

        // Indexers should not need a follow-up storage read — the event
        // carries the full new settings payload.
        let expected = RuntimeEvent::StorageProvider(crate::Event::ProviderSettingsUpdated {
            provider: 1,
            settings: new_settings,
        });
        assert!(
            frame_system::Pallet::<Test>::events()
                .iter()
                .any(|r| r.event == expected),
            "ProviderSettingsUpdated event with full settings was not emitted"
        );
    });
}

#[test]
fn set_extensions_blocked_works_on_active_agreement() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        setup_agreement(2, 1, 100, 100);

        assert_ok!(StorageProvider::set_extensions_blocked(
            RuntimeOrigin::signed(2),
            0,
            true
        ));
        let agreement = StorageAgreements::<Test>::get(0, 2).unwrap();
        assert!(agreement.extensions_blocked);

        assert_ok!(StorageProvider::set_extensions_blocked(
            RuntimeOrigin::signed(2),
            0,
            false
        ));
        let agreement = StorageAgreements::<Test>::get(0, 2).unwrap();
        assert!(!agreement.extensions_blocked);
    });
}

#[test]
fn set_extensions_blocked_fails_after_agreement_expires() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        // duration = 100 → expires_at = current_block + 100
        setup_agreement(2, 1, 100, 100);

        let agreement = StorageAgreements::<Test>::get(0, 2).unwrap();

        // At expires_at exactly, the agreement is no longer extendable
        // (strict `<` in the pallet guard).
        run_to_block(agreement.expires_at);
        assert_noop!(
            StorageProvider::set_extensions_blocked(RuntimeOrigin::signed(2), 0, true),
            Error::<Test>::AgreementExpired
        );

        // Past expiry, same rejection.
        run_to_block(agreement.expires_at + 1);
        assert_noop!(
            StorageProvider::set_extensions_blocked(RuntimeOrigin::signed(2), 0, true),
            Error::<Test>::AgreementExpired
        );
    });
}

#[test]
fn establish_agreement_fails_when_capacity_exceeded() {
    new_test_ext().execute_with(|| {
        // Setup provider with max_capacity of 50 bytes (stake of 200 can
        // back this)
        register_provider_with_settings(
            2,
            200,
            ProviderSettings {
                min_duration: 0u64,
                max_duration: 1000u64,
                price_per_byte: 1u64,
                accepting_primary: true,
                replica_sync_price: None,
                accepting_extensions: true,
                max_capacity: 50,
                min_agreement_bytes: 0,
            },
        );

        // Terms for 60 bytes exceed max_capacity of 50. The capacity
        // check runs after the owner's nonce counter advances, so assert
        // the error only.
        let (terms, sig) = signed_primary_terms(2, 1, BucketTarget::New, 60, 10);
        assert_err!(
            StorageProvider::create_bucket_with_primary(
                RuntimeOrigin::signed(1),
                2,
                terms,
                sig,
                storage_primitives::Visibility::Public
            ),
            Error::<Test>::CapacityExceeded
        );
    });
}

#[test]
fn establish_agreement_fails_when_below_min_agreement_bytes() {
    new_test_ext().execute_with(|| {
        register_provider_with_settings(
            2,
            200,
            ProviderSettings {
                accepting_primary: true,
                min_agreement_bytes: 40,
                ..Default::default()
            },
        );

        let (terms, sig) = signed_primary_terms(2, 1, BucketTarget::New, 39, 10);
        assert_err!(
            StorageProvider::create_bucket_with_primary(
                RuntimeOrigin::signed(1),
                2,
                terms,
                sig,
                storage_primitives::Visibility::Public
            ),
            Error::<Test>::MaxBytesBelowMinimum
        );

        // Exactly the minimum is accepted.
        setup_agreement(2, 1, 40, 10);
        assert_eq!(Providers::<Test>::get(2).unwrap().committed_bytes, 40);
    });
}

#[test]
fn establish_agreement_works_with_unlimited_capacity() {
    new_test_ext().execute_with(|| {
        // Default settings have max_capacity = 0 which means unlimited
        register_provider(2, 200);

        // Agreement for 100 bytes succeeds (capacity is unlimited, stake
        // of 200 covers 100 bytes)
        setup_agreement(2, 1, 100, 10);

        let provider = Providers::<Test>::get(2).unwrap();
        assert_eq!(provider.committed_bytes, 100);
    });
}

#[test]
fn establish_agreement_works_within_capacity() {
    new_test_ext().execute_with(|| {
        // Set max_capacity to 150 bytes (stake of 200 covers this)
        register_provider_with_settings(
            2,
            200,
            ProviderSettings {
                min_duration: 0u64,
                max_duration: 1000u64,
                price_per_byte: 1u64,
                accepting_primary: true,
                replica_sync_price: None,
                accepting_extensions: true,
                max_capacity: 150,
                min_agreement_bytes: 0,
            },
        );

        // Agreement for 100 bytes (within capacity) succeeds
        setup_agreement(2, 1, 100, 10);

        let provider = Providers::<Test>::get(2).unwrap();
        assert_eq!(provider.committed_bytes, 100);
        assert_eq!(provider.settings.max_capacity, 150);
    });
}

/// The deposit is a real cost: an account that can fund the stake but not
/// the record's deposit cannot register.
#[test]
fn register_provider_fails_without_funds_for_the_deposit() {
    new_test_ext().execute_with(|| {
        // Stake plus the existential deposit, nothing left for the 10.
        assert_ok!(Balances::force_set_balance(RuntimeOrigin::root(), 9, 101));
        let multiaddr = b"/ip4/127.0.0.1/tcp/3000".to_vec();
        assert_noop!(
            StorageProvider::register_provider(
                RuntimeOrigin::signed(9),
                multiaddr.try_into().unwrap(),
                test_public_key(),
                100
            ),
            sp_runtime::TokenError::FundsUnavailable
        );
    });
}
