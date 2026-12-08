// SPDX-License-Identifier: Apache-2.0

//! Storage version 1 to 2, on version 1 state with two providers. A runtime
//! upgrade that leaves a provider undecodable removes it from the chain's
//! clients.

use super::*;
use crate::migrations::v2::{v1, MigrateV1ToV2};
use codec::Encode;
use frame_support::{
    storage::unhashed,
    traits::{GetStorageVersion, OnRuntimeUpgrade, StorageVersion},
};

/// Rewrites every provider in the version 1 layout.
fn downgrade_providers_to_v1() {
    for (who, provider) in Providers::<Test>::iter().collect::<Vec<_>>() {
        unhashed::put(
            &Providers::<Test>::hashed_key_for(who),
            &v1::ProviderInfo::<Test> {
                multiaddr: provider.multiaddr,
                public_key: provider.public_key,
                stake: provider.stake,
                committed_bytes: provider.committed_bytes,
                settings: provider.settings,
                stats: v1::ProviderStats {
                    registered_at: provider.stats.registered_at,
                    agreements_total: provider.stats.agreements_total,
                    agreements_extended: provider.stats.agreements_extended,
                    agreements_not_extended: provider.stats.agreements_not_extended,
                    agreements_burned: provider.stats.agreements_burned,
                    total_bytes_committed: provider.stats.total_bytes_committed,
                    challenges_received_authorized: provider.stats.challenges_received_authorized,
                    challenges_received_public: provider.stats.challenges_received_public,
                    challenges_failed: provider.stats.challenges_failed,
                    lifetime_revenue: provider.stats.lifetime_revenue,
                },
                deregister_at: provider.deregister_at,
                deposit: provider.deposit,
            },
        );
    }
}

#[test]
fn providers_keep_their_values_and_start_with_nothing_burned() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        register_provider(3, 300);
        setup_agreement(2, 1, 50, 100);
        // Non-default values in the fields around the new one, so a shifted
        // layout changes them.
        Providers::<Test>::mutate(2, |provider| {
            let stats = &mut provider.as_mut().unwrap().stats;
            stats.agreements_burned = 7;
            stats.total_bytes_committed = 99;
            stats.lifetime_revenue = 1234;
        });
        let before: Vec<_> = Providers::<Test>::iter().collect();
        assert_eq!(before.len(), 2);

        downgrade_providers_to_v1();
        StorageVersion::new(1).put::<StorageProvider>();

        MigrateV1ToV2::<Test>::on_runtime_upgrade();

        assert_eq!(StorageProvider::on_chain_storage_version(), 2);
        for (who, before) in before {
            let after = Providers::<Test>::get(who).unwrap();
            assert_eq!(after.stats.amount_burned, 0);
            assert_eq!(after.encode(), before.encode());
        }
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn version_2_state_is_left_unchanged() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let before = Providers::<Test>::get(2).unwrap().encode();

        MigrateV1ToV2::<Test>::on_runtime_upgrade();

        assert_eq!(Providers::<Test>::get(2).unwrap().encode(), before);
    });
}
