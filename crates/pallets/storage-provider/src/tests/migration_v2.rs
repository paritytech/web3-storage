// SPDX-License-Identifier: Apache-2.0

//! Storage version 1 to 2, on version 1 state with two buckets, three
//! agreements and an open challenge. A runtime upgrade that leaves any of it
//! undecodable breaks every client of the chain.

use super::*;
use crate::migrations::v2::{v1, MigrateV1ToV2};
use frame_support::{
    storage::unhashed,
    traits::{GetStorageVersion, OnRuntimeUpgrade, StorageVersion},
};
use storage_primitives::{AgreementId, ChunkLocation};

/// Rewrites the bucket, its agreements and the challenge in the version 1
/// layout, the way spec 5003 stored them.
fn downgrade_to_v1(bucket_id: u64, challenge_id: ChallengeId<u64>) {
    let bucket = Buckets::<Test>::get(bucket_id).unwrap();
    unhashed::put(
        &Buckets::<Test>::hashed_key_for(bucket_id),
        &v1::Bucket::<Test> {
            members: bucket.members,
            visibility: bucket.visibility,
            frozen_start_seq: bucket.frozen_start_seq,
            min_providers: bucket.min_providers,
            primary_providers: bucket.primary_providers,
            snapshot: bucket.snapshot,
            historical_roots: bucket.historical_roots,
            total_snapshots: bucket.total_snapshots,
            creator: bucket.creator,
            deposit: bucket.deposit,
        },
    );
    for (provider, agreement) in StorageAgreements::<Test>::iter_prefix(bucket_id) {
        unhashed::put(
            &StorageAgreements::<Test>::hashed_key_for(bucket_id, provider),
            &v1::StorageAgreement::<Test> {
                owner: agreement.owner,
                max_bytes: agreement.max_bytes,
                payment_locked: agreement.payment_locked,
                price_per_byte: agreement.price_per_byte,
                expires_at: agreement.expires_at,
                extensions_blocked: agreement.extensions_blocked,
                role: agreement.role,
                started_at: agreement.started_at,
                depositor: agreement.depositor,
                deposit: agreement.deposit,
            },
        );
    }
    if let Some(challenge) = Challenges::<Test>::get(challenge_id.deadline, challenge_id.index) {
        unhashed::put(
            &Challenges::<Test>::hashed_key_for(challenge_id.deadline, challenge_id.index),
            &v1::Challenge::<Test> {
                bucket_id: challenge.bucket_id,
                provider: challenge.provider,
                challenger: challenge.challenger,
                commitment: challenge.commitment,
                target: challenge.target,
                deposit: challenge.deposit,
                authorized: challenge.authorized,
                created_at: challenge.created_at,
            },
        );
    }
}

#[test]
fn every_agreement_gets_an_id_and_the_state_stays_valid() {
    new_test_ext().execute_with(|| {
        // The first bucket has primaries 2 and 3 and a checkpoint signed by
        // 2, the second bucket has primary 2.
        let (first, _) = setup_signed_checkpoint();
        setup_added_primary(3, 1, first, 50, 100);
        let second = setup_agreement(2, 1, 50, 100);

        assert_ok!(StorageProvider::challenge_checkpoint(
            RuntimeOrigin::signed(4),
            first,
            2,
            ChunkLocation {
                leaf_index: 0,
                chunk_index: 0,
            },
        ));
        let (deadline, index, before) = Challenges::<Test>::iter().next().unwrap();
        let challenge_id = ChallengeId { deadline, index };
        let agreements_before: Vec<_> = StorageAgreements::<Test>::iter().collect();

        downgrade_to_v1(first, challenge_id);
        downgrade_to_v1(second, challenge_id);
        StorageVersion::new(1).put::<StorageProvider>();

        MigrateV1ToV2::<Test>::on_runtime_upgrade();

        assert_eq!(StorageProvider::on_chain_storage_version(), 2);
        // Ids are unique within a bucket and the counter is past all of them.
        let mut first_ids: Vec<_> = StorageAgreements::<Test>::iter_prefix(first)
            .map(|(_, agreement)| agreement.agreement_id)
            .collect();
        first_ids.sort();
        assert_eq!(first_ids, vec![AgreementId(0), AgreementId(1)]);
        assert_eq!(
            Buckets::<Test>::get(first).unwrap().next_agreement_id,
            AgreementId(2)
        );
        assert_eq!(agreement_id_of(2, second), AgreementId(0));
        assert_eq!(
            Buckets::<Test>::get(second).unwrap().next_agreement_id,
            AgreementId(1)
        );
        // Every other field keeps its value.
        for (bucket_id, provider, before) in agreements_before {
            let after = StorageAgreements::<Test>::get(bucket_id, provider).unwrap();
            assert_eq!(
                StorageAgreement {
                    agreement_id: before.agreement_id,
                    ..after
                },
                before
            );
        }
        let after = Challenges::<Test>::get(deadline, index).unwrap();
        assert_eq!(after.agreement_id, agreement_id_of(2, first));
        assert_eq!(
            Challenge {
                agreement_id: before.agreement_id,
                ..after
            },
            before
        );
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn version_2_state_is_left_unchanged() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 100, 100);
        let before = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();

        MigrateV1ToV2::<Test>::on_runtime_upgrade();

        assert_eq!(
            StorageAgreements::<Test>::get(bucket_id, 2).unwrap(),
            before
        );
    });
}
