// SPDX-License-Identifier: Apache-2.0

//! Storage version 1 to 2: buckets stored with inline members move their
//! members into `BucketMembers` without losing a member, a role, a depositor
//! or a deposit ticket.

use super::*;
use crate::migrations::v2::{v1, MigrateV1ToV2};
use frame_support::{
    pallet_prelude::Encode,
    traits::{Consideration, GetStorageVersion, OnRuntimeUpgrade, StorageVersion},
    BoundedVec,
};
use storage_primitives::{Commitment, Visibility};

type Migration = MigrateV1ToV2<Test>;

fn ticket(who: u64) -> TicketOf<Test> {
    <Test as Config>::StorageDeposit::new(&who, StorageProvider::member_footprint()).unwrap()
}

fn v1_member(account: u64, role: Role, depositor: u64) -> v1::Member<Test> {
    v1::Member {
        account,
        role,
        depositor,
        deposit: ticket(depositor),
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
    MemberBuckets::<Test>::insert(account, BoundedVec::truncate_from(buckets.to_vec()));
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
fn does_nothing_on_a_version_2_chain() {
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
        StorageVersion::new(1).put::<StorageProvider>();

        Migration::on_runtime_upgrade();

        assert_eq!(AgreementOwners::<Test>::get(bucket_id, 1), 2);
        assert_eq!(AgreementOwners::<Test>::get(other, 5), 1);
        assert_eq!(AgreementOwners::<Test>::iter().count(), 2);
    });
}
