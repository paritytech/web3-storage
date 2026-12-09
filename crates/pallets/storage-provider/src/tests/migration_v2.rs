// SPDX-License-Identifier: Apache-2.0

//! Tests of the storage version 1 to 2 migration (`migrations/v2.rs`): every
//! open challenge keeps its fields and gets the kind that accepts the
//! responses version 1 accepted for it.

use super::*;
use crate::migrations::v2::{v1, MigrateV1ToV2};
use frame_support::{
    storage::unhashed,
    traits::{GetStorageVersion, OnRuntimeUpgrade, StorageVersion},
};
use sp_core::H256;
use storage_primitives::{ChunkLocation, Commitment};

type Migration = MigrateV1ToV2<Test>;

const COMMITMENT: Commitment = Commitment {
    mmr_root: H256::repeat_byte(0xAB),
    start_seq: 3,
    leaf_count: 10,
};
const TARGET: ChunkLocation = ChunkLocation {
    leaf_index: 4,
    chunk_index: 5,
};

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
