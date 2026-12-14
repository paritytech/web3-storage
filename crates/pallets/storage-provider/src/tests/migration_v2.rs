// SPDX-License-Identifier: Apache-2.0

//! Storage version 1 to 2 on the state release v0.5.3-paseo left on
//! previewnet: providers that carry `deregister_at` and a separate
//! `PendingChallenges` map, and open challenges without a kind. A runtime
//! upgrade that leaves a provider undecodable breaks every client of the
//! chain. Every open challenge keeps its fields and gets the kind that
//! accepts the responses version 1 accepted for it. Buckets stored with inline
//! members move their members into `BucketMembers` without losing a member, a
//! role, a depositor or a deposit ticket.

use super::*;
use crate::migrations::v2::{v1, MigrateV1ToV2};
use codec::Encode;
use frame_support::{
    storage::{storage_prefix, unhashed},
    traits::{Consideration, GetStorageVersion, OnRuntimeUpgrade, StorageVersion},
    BoundedVec,
};
use sp_core::H256;
use storage_primitives::{ChunkLocation, Commitment, Visibility};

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

/// Rewrites a bucket created by the current pallet in the version 1 layout:
/// members inline, no `BucketMembers` or `AgreementOwners` entries.
fn put_v1_bucket(bucket_id: u64) {
    let bucket = Buckets::<Test>::get(bucket_id).expect("bucket exists");
    let members = BucketMembers::<Test>::drain_prefix(bucket_id)
        .map(|(account, member)| v1::Member {
            account,
            role: member.role,
            depositor: member.depositor,
            deposit: member.deposit,
        })
        .collect::<Vec<_>>();
    let _ = AgreementOwners::<Test>::clear_prefix(bucket_id, u32::MAX, None);
    v1::Buckets::<Test>::insert(
        bucket_id,
        v1::Bucket {
            members: BoundedVec::truncate_from(members),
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
}

/// Rewrites `MemberBuckets` in the version 1 layout: one vector of bucket ids
/// per account. Returns the `(account, bucket id)` pairs it contained.
fn put_v1_member_buckets() -> Vec<(u64, u64)> {
    let mut keys: Vec<(u64, u64)> = MemberBuckets::<Test>::drain()
        .map(|(account, bucket_id, ())| (account, bucket_id))
        .collect();
    keys.sort();
    for (account, bucket_id) in &keys {
        v1::MemberBuckets::<Test>::append(account, bucket_id);
    }
    keys
}

fn member_bucket_keys() -> Vec<(u64, u64)> {
    let mut keys: Vec<(u64, u64)> = MemberBuckets::<Test>::iter_keys().collect();
    keys.sort();
    keys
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
        put_v1_bucket(bucket_id);
        let index = put_v1_member_buckets();
        StorageVersion::new(1).put::<StorageProvider>();

        Migration::on_runtime_upgrade();

        assert_eq!(member_bucket_keys(), index);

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

/// Version 1 stores the buckets of an account as one vector under the
/// account. The double map of version 2 stores one key per bucket under the
/// same storage prefix, so the old entries are removed before the first new
/// key is written.
#[test]
fn member_buckets_become_one_key_per_bucket() {
    new_test_ext().execute_with(|| {
        StorageVersion::new(1).put::<StorageProvider>();
        v1::MemberBuckets::<Test>::insert(1, vec![0, 1, 7]);
        v1::MemberBuckets::<Test>::insert(2, vec![1]);
        v1::MemberBuckets::<Test>::insert(3, vec![0, 5_000]);

        Migration::on_runtime_upgrade();

        let mut keys: Vec<(u64, u64)> = MemberBuckets::<Test>::iter_keys().collect();
        keys.sort();
        assert_eq!(
            keys,
            vec![(1, 0), (1, 1), (1, 7), (2, 1), (3, 0), (3, 5_000)]
        );
        assert_eq!(v1::MemberBuckets::<Test>::iter().count(), 0);
        assert_eq!(StorageProvider::query_member_buckets(1, None, 10).len(), 3);
    });
}

fn member_ticket(who: u64) -> TicketOf<Test> {
    <Test as Config>::StorageDeposit::new(&who, StorageProvider::member_footprint()).unwrap()
}

fn v1_member(account: u64, role: Role, depositor: u64) -> v1::Member<Test> {
    v1::Member {
        account,
        role,
        depositor,
        deposit: member_ticket(depositor),
    }
}

fn v1_bucket(creator: u64, members: Vec<v1::Member<Test>>) -> v1::Bucket<Test> {
    v1::Bucket {
        members: BoundedVec::truncate_from(members),
        visibility: Visibility::Private,
        frozen_start_seq: Some(3),
        min_providers: 2,
        primary_providers: Default::default(),
        snapshot: None,
        historical_roots: [(0, Commitment::default()); 6],
        total_snapshots: 5,
        creator,
        deposit: <Test as Config>::StorageDeposit::new(
            &creator,
            StorageProvider::bucket_footprint(),
        )
        .unwrap(),
    }
}

fn index(account: u64, buckets: &[u64]) {
    v1::MemberBuckets::<Test>::insert(account, buckets.to_vec());
}

#[test]
fn moves_every_member_and_sets_the_counters() {
    new_test_ext().execute_with(|| {
        StorageVersion::new(1).put::<StorageProvider>();
        v1::Buckets::<Test>::insert(
            0,
            v1_bucket(
                1,
                vec![
                    v1_member(1, Role::Admin, 1),
                    v1_member(2, Role::Admin, 1),
                    v1_member(3, Role::Reader, 1),
                    v1_member(4, Role::Writer, 2),
                ],
            ),
        );
        v1::Buckets::<Test>::insert(
            1,
            v1_bucket(
                2,
                vec![v1_member(2, Role::Admin, 2), v1_member(3, Role::Reader, 2)],
            ),
        );
        index(1, &[0]);
        index(2, &[0, 1]);
        index(3, &[0, 1]);
        index(4, &[0]);
        let held_before: Vec<u64> = (1..=4)
            .map(|who| {
                <Balances as frame_support::traits::fungible::InspectHold<u64>>::balance_on_hold(
                    &HoldReason::StorageDeposit.into(),
                    &who,
                )
            })
            .collect();
        let old: Vec<(u64, u64, Role, u64, TicketOf<Test>)> = v1::Buckets::<Test>::iter()
            .flat_map(|(id, b)| {
                b.members
                    .into_iter()
                    .map(move |m| (id, m.account, m.role, m.depositor, m.deposit))
            })
            .collect();
        assert_eq!(old.len(), 6);

        Migration::on_runtime_upgrade();

        assert_eq!(StorageProvider::on_chain_storage_version(), 2);
        assert_eq!(BucketMembers::<Test>::iter().count(), 6);
        for (bucket_id, account, role, depositor, deposit) in old {
            let entry = BucketMembers::<Test>::get(bucket_id, account).unwrap();
            assert_eq!(entry.role, role);
            assert_eq!(entry.depositor, depositor);
            assert_eq!(entry.deposit, deposit);
        }
        let first = Buckets::<Test>::get(0).unwrap();
        assert_eq!((first.member_count, first.admin_count), (4, 2));
        assert_eq!(first.creator, 1);
        assert_eq!(first.visibility, Visibility::Private);
        assert_eq!(first.frozen_start_seq, Some(3));
        assert_eq!(first.min_providers, 2);
        assert_eq!(first.total_snapshots, 5);
        let second = Buckets::<Test>::get(1).unwrap();
        assert_eq!((second.member_count, second.admin_count), (2, 1));
        let held_after: Vec<u64> = (1..=4)
            .map(|who| {
                <Balances as frame_support::traits::fungible::InspectHold<u64>>::balance_on_hold(
                    &HoldReason::StorageDeposit.into(),
                    &who,
                )
            })
            .collect();
        assert_eq!(held_before, held_after);
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn buckets_stay_as_stored_at_version_2() {
    new_test_ext().execute_with(|| {
        let bucket = create_bucket(1, 1);
        StorageVersion::new(2).put::<StorageProvider>();
        let before = Buckets::<Test>::get(bucket).unwrap().encode();

        Migration::on_runtime_upgrade();

        assert_eq!(Buckets::<Test>::get(bucket).unwrap().encode(), before);
        assert_eq!(BucketMembers::<Test>::iter().count(), 1);
    });
}

#[test]
fn backfills_the_agreement_owner_index() {
    new_test_ext().execute_with(|| {
        priced_provider(2, 200);
        replica_provider(3, 200);
        let bucket_id = setup_agreement(2, 1, 20, 100);
        setup_replica_agreement(
            3,
            1,
            bucket_id,
            20,
            100,
            storage_primitives::ReplicaTerms {
                sync_balance: 100,
                min_sync_interval: 10,
                sync_price: 10,
            },
        );
        let other = setup_agreement(2, 5, 10, 100);
        let _ = AgreementOwners::<Test>::clear(u32::MAX, None);
        let _ = BucketMembers::<Test>::clear(u32::MAX, None);
        for (id, creator) in [(bucket_id, 1), (other, 5)] {
            let mut bucket = v1_bucket(creator, vec![v1_member(creator, Role::Admin, creator)]);
            bucket.primary_providers = BoundedVec::truncate_from(vec![2]);
            v1::Buckets::<Test>::insert(id, bucket);
        }
        let index = put_v1_member_buckets();
        StorageVersion::new(1).put::<StorageProvider>();

        Migration::on_runtime_upgrade();

        assert_eq!(member_bucket_keys(), index);

        assert_eq!(AgreementOwners::<Test>::get(bucket_id, 1), 2);
        assert_eq!(AgreementOwners::<Test>::get(other, 5), 1);
        assert_eq!(AgreementOwners::<Test>::iter().count(), 2);
    });
}

#[cfg(feature = "try-runtime")]
#[test]
fn try_runtime_checks_pass() {
    new_test_ext().execute_with(|| {
        put_v1_state();
        v1::MemberBuckets::<Test>::insert(1, vec![0, 3]);

        let state = Migration::pre_upgrade().expect("pre_upgrade");
        Migration::on_runtime_upgrade();
        Migration::post_upgrade(state).expect("post_upgrade");
    });
}
