// SPDX-License-Identifier: Apache-2.0

//! Storage version 1 to 2 on the state release v0.5.3-paseo left on
//! previewnet: providers that carry `deregister_at` and a separate
//! `PendingChallenges` map, and open challenges without a kind. A runtime
//! upgrade that leaves a provider undecodable breaks every client of the
//! chain. Every open challenge keeps its fields and gets the kind that
//! accepts the responses version 1 accepted for it.

use super::*;
use crate::migrations::v2::{v1, MigrateV1ToV2};
use codec::Encode;
use frame_support::{
    storage::{storage_prefix, unhashed},
    traits::{GetStorageVersion, OnRuntimeUpgrade, StorageVersion},
};
use sp_core::H256;
use storage_primitives::{ChunkLocation, Commitment};

type Migration = MigrateV1ToV2<Test>;

const MULTIADDR: &[u8] = b"/dns4/provider/tcp/443";

const COMMITMENT: Commitment = Commitment {
    mmr_root: H256::repeat_byte(0xAB),
    start_seq: 3,
    leaf_count: 10,
};
const TARGET: ChunkLocation = ChunkLocation {
    leaf_index: 4,
    chunk_index: 5,
};

fn v1_provider(
    seed: u64,
    deregister_at: Option<u64>,
    deposit: TicketOf<Test>,
) -> v1::ProviderInfo<Test> {
    v1::ProviderInfo {
        multiaddr: MULTIADDR.to_vec().try_into().unwrap(),
        public_key: test_public_key(),
        stake: 1_000 + seed,
        committed_bytes: 20 + seed,
        settings: ProviderSettings {
            min_duration: 100 + seed,
            max_duration: 100_000,
            price_per_byte: 3,
            accepting_primary: false,
            replica_sync_price: Some(4),
            accepting_extensions: false,
            max_capacity: 9_999,
            min_agreement_bytes: 5,
        },
        stats: ProviderStats {
            registered_at: 7,
            agreements_total: 11,
            agreements_extended: 12,
            agreements_not_extended: 13,
            agreements_burned: 14,
            total_bytes_committed: 15,
            challenges_received_authorized: 1,
            challenges_received_public: 2,
            challenges_failed: 3,
            lifetime_revenue: 77,
        },
        deregister_at,
        deposit,
    }
}

fn by_bucket_key(bucket: u64, provider: u64) -> Vec<u8> {
    PendingChallengesByBucket::<Test>::hashed_key_for(bucket, provider)
}

fn put_v1_state() {
    StorageVersion::new(1).put::<StorageProvider>();
    for (who, deregister_at) in [(1, Some(500)), (2, None), (3, None)] {
        v1::Providers::<Test>::insert(who, v1_provider(who, deregister_at, agreement_deposit(who)));
    }
    v1::PendingChallenges::<Test>::insert(1, 2);
    v1::PendingChallenges::<Test>::insert(2, 5);
    PendingChallengesByBucket::<Test>::insert(9, 1, 4);
}

/// Every field distinct, so a mapping that swaps two of them fails.
fn v1_challenge(bucket_id: u64, provider: u64) -> v1::Challenge<Test> {
    v1::Challenge {
        bucket_id,
        provider,
        challenger: 7,
        commitment: COMMITMENT,
        target: TARGET,
        deposit: 100,
        authorized: true,
        created_at: 9,
    }
}

fn put_v1_challenge(deadline: u64, index: u16, challenge: &v1::Challenge<Test>) {
    unhashed::put(
        &Challenges::<Test>::hashed_key_for(deadline, index),
        challenge,
    );
}

#[test]
fn providers_decode_with_pending_challenges_from_the_old_map() {
    new_test_ext().execute_with(|| {
        put_v1_state();
        let olds: Vec<_> = (1u64..=3)
            .map(|who| v1::Providers::<Test>::get(who).expect("v1 provider"))
            .collect();

        Migration::on_runtime_upgrade();

        for ((who, expected_pending), old) in [(1u64, 2u32), (2, 5), (3, 0)].into_iter().zip(olds) {
            let new = Providers::<Test>::get(who).expect("provider kept");
            assert_eq!(new.pending_challenges, expected_pending);
            assert_eq!(new.multiaddr, old.multiaddr);
            assert_eq!(new.public_key, old.public_key);
            assert_eq!(new.stake, old.stake);
            assert_eq!(new.committed_bytes, old.committed_bytes);
            assert_eq!(new.settings, old.settings);
            assert_eq!(new.stats, old.stats);
            assert_eq!(new.deposit.encode(), old.deposit.encode());
        }
    });
}

#[test]
fn announced_provider_keeps_its_accepting_flags() {
    new_test_ext().execute_with(|| {
        put_v1_state();

        Migration::on_runtime_upgrade();

        let settings = Providers::<Test>::get(1).unwrap().settings;
        assert!(!settings.accepting_primary);
        assert!(!settings.accepting_extensions);
    });
}

#[test]
fn old_map_is_emptied_and_the_bucket_map_is_untouched() {
    new_test_ext().execute_with(|| {
        put_v1_state();
        let old_prefix = storage_prefix(b"StorageProvider", b"PendingChallenges");

        Migration::on_runtime_upgrade();

        assert!(!unhashed::contains_prefixed_key(&old_prefix));
        assert_eq!(PendingChallengesByBucket::<Test>::get(9, 1), 4);
        assert!(unhashed::exists(&by_bucket_key(9, 1)));
    });
}

/// Version 1 has no `ProviderBuckets`; the migration builds it from the
/// agreements of every provider, replicas included.
#[test]
fn provider_buckets_is_built_from_the_agreements() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        register_provider(3, 200);
        let first = setup_agreement(2, 1, 10, 100);
        let second = setup_agreement(3, 4, 10, 100);
        setup_added_primary(3, 1, first, 10, 100);
        let _ = ProviderBuckets::<Test>::clear(u32::MAX, None);
        put_v1_state();

        Migration::on_runtime_upgrade();

        let mut of_2: Vec<u64> = ProviderBuckets::<Test>::iter_key_prefix(2).collect();
        let mut of_3: Vec<u64> = ProviderBuckets::<Test>::iter_key_prefix(3).collect();
        of_2.sort();
        of_3.sort();
        let mut expected_3 = vec![first, second];
        expected_3.sort();
        assert_eq!(of_2, vec![first]);
        assert_eq!(of_3, expected_3);
    });
}

#[test]
fn storage_version_becomes_2_and_a_second_run_changes_nothing() {
    new_test_ext().execute_with(|| {
        put_v1_state();

        Migration::on_runtime_upgrade();
        assert_eq!(StorageProvider::on_chain_storage_version(), 2);
        let after_first: Vec<_> = Providers::<Test>::iter().collect();
        let root_first = sp_io::storage::root(sp_runtime::StateVersion::V1);

        Migration::on_runtime_upgrade();

        assert_eq!(StorageProvider::on_chain_storage_version(), 2);
        assert_eq!(Providers::<Test>::iter().count(), after_first.len());
        assert_eq!(
            sp_io::storage::root(sp_runtime::StateVersion::V1),
            root_first
        );
    });
}

#[test]
fn open_challenges_keep_their_fields_and_get_a_kind() {
    new_test_ext().execute_with(|| {
        // Provider 2 is a primary of the bucket and provider 5 a replica.
        // Provider 6 has no agreement on it.
        let bucket_id = super::challenge::setup_with_snapshot(2, 1);
        super::visibility::add_synced_replica(bucket_id, 5, 4);
        put_v1_challenge(101, 0, &v1_challenge(bucket_id, 2));
        put_v1_challenge(101, 1, &v1_challenge(bucket_id, 5));
        put_v1_challenge(150, 0, &v1_challenge(bucket_id, 6));
        StorageVersion::new(1).put::<StorageProvider>();

        Migration::on_runtime_upgrade();

        assert_eq!(StorageProvider::on_chain_storage_version(), 2);
        assert_eq!(
            Challenges::<Test>::get(101, 0),
            Some(Challenge {
                bucket_id,
                provider: 2,
                challenger: 7,
                commitment: COMMITMENT,
                kind: ChallengeKind::Offchain,
                target: TARGET,
                deposit: 100,
                authorized: true,
                created_at: 9,
            })
        );
        assert_eq!(
            Challenges::<Test>::get(101, 1).unwrap().kind,
            ChallengeKind::Replica
        );
        assert_eq!(
            Challenges::<Test>::get(150, 0).unwrap().kind,
            ChallengeKind::Replica
        );
        assert_eq!(Challenges::<Test>::iter().count(), 3);
    });
}

/// The migration runs only on storage version 1. At version 2 a challenge
/// already has a kind and stays as stored.
#[test]
fn migration_does_nothing_at_version_2() {
    new_test_ext().execute_with(|| {
        let bucket_id = super::challenge::setup_with_snapshot(2, 1);
        assert_ok!(StorageProvider::challenge_checkpoint(
            RuntimeOrigin::signed(3),
            bucket_id,
            2,
            ChunkLocation {
                leaf_index: 0,
                chunk_index: 0,
            },
        ));
        let deadline = System::block_number() + 100;
        let challenge = Challenges::<Test>::get(deadline, 0).expect("challenge created");
        StorageVersion::new(2).put::<StorageProvider>();

        Migration::on_runtime_upgrade();

        assert_eq!(Challenges::<Test>::get(deadline, 0), Some(challenge));
    });
}

#[cfg(feature = "try-runtime")]
#[test]
fn try_runtime_checks_pass() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        setup_agreement(2, 1, 10, 100);
        let _ = ProviderBuckets::<Test>::clear(u32::MAX, None);
        put_v1_state();

        let state = Migration::pre_upgrade().expect("pre_upgrade");
        Migration::on_runtime_upgrade();
        Migration::post_upgrade(state).expect("post_upgrade");
    });
}
