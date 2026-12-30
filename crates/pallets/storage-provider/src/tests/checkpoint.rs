// SPDX-License-Identifier: Apache-2.0

use super::*;
use sp_core::H256;
use storage_primitives::Commitment;

#[test]
fn checkpoint_fails_not_writer() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);

        // Account 3 is not a member
        assert_noop!(
            StorageProvider::checkpoint(
                RuntimeOrigin::signed(3),
                0,
                Commitment {
                    mmr_root: H256::repeat_byte(0xAA),
                    start_seq: 0,
                    leaf_count: 10,
                },
                Default::default(),
            ),
            Error::<Test>::NotBucketWriter
        );
    });
}

#[test]
fn checkpoint_fails_no_bucket() {
    new_test_ext().execute_with(|| {
        assert_noop!(
            StorageProvider::checkpoint(
                RuntimeOrigin::signed(1),
                999,
                Commitment {
                    mmr_root: H256::repeat_byte(0xAA),
                    start_seq: 0,
                    leaf_count: 10,
                },
                Default::default(),
            ),
            Error::<Test>::BucketNotFound
        );
    });
}

#[test]
fn checkpoint_works() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);
        let commitment = Commitment {
            mmr_root: H256::repeat_byte(0xAA),
            start_seq: 0,
            leaf_count: 10,
        };

        assert_ok!(StorageProvider::checkpoint(
            RuntimeOrigin::signed(1),
            bucket_id,
            commitment,
            sign_commitment(bucket_id, commitment, &[2]),
        ));

        let bucket = Buckets::<Test>::get(bucket_id).unwrap();
        let snapshot = bucket.snapshot.unwrap();
        assert_eq!(snapshot.commitment.mmr_root, H256::repeat_byte(0xAA));
        assert_eq!(snapshot.commitment.leaf_count, 10);
    });
}

#[test]
fn checkpoint_records_the_commitment_in_historical_roots() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);
        // Anchor block 7 crosses the prime-3 and prime-7 boundaries only.
        System::set_block_number(7);
        let commitment = Commitment {
            mmr_root: H256::repeat_byte(0xAA),
            start_seq: 4,
            leaf_count: 10,
        };
        assert_ok!(StorageProvider::checkpoint(
            RuntimeOrigin::signed(1),
            bucket_id,
            commitment,
            sign_commitment(bucket_id, commitment, &[2]),
        ));

        let roots = Buckets::<Test>::get(bucket_id).unwrap().historical_roots;
        // The whole commitment is stored, so a replica syncing to this root
        // later records a range challenge_replica can bind to.
        assert_eq!(roots[0], (2, commitment));
        assert_eq!(roots[1], (1, commitment));
        assert_eq!(roots[2], (0, Commitment::default()));
    });
}

#[test]
fn extend_checkpoint_fails_no_snapshot() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);

        assert_noop!(
            StorageProvider::extend_checkpoint(RuntimeOrigin::signed(1), 0, Default::default(),),
            Error::<Test>::NoSnapshot
        );
    });
}

#[test]
fn extend_checkpoint_works_after_initial_checkpoint() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);
        let commitment = Commitment {
            mmr_root: H256::repeat_byte(0xAA),
            start_seq: 0,
            leaf_count: 10,
        };
        assert_ok!(StorageProvider::checkpoint(
            RuntimeOrigin::signed(1),
            bucket_id,
            commitment,
            sign_commitment(bucket_id, commitment, &[2]),
        ));

        // A call with no signatures from a non-member succeeds and emits no
        // event.
        System::set_block_number(1);
        System::reset_events();
        assert_ok!(StorageProvider::extend_checkpoint(
            RuntimeOrigin::signed(9),
            bucket_id,
            Default::default(),
        ));
        assert!(System::events().is_empty());

        // The same holds when every submitted signer is already recorded.
        let signers = || {
            Buckets::<Test>::get(bucket_id)
                .unwrap()
                .snapshot
                .unwrap()
                .primary_signers
        };
        let signers_before = signers();
        assert_ok!(StorageProvider::extend_checkpoint(
            RuntimeOrigin::signed(9),
            bucket_id,
            sign_commitment(bucket_id, commitment, &[2]),
        ));
        assert!(System::events().is_empty());
        assert_eq!(signers(), signers_before);
    });
}

#[test]
fn extend_checkpoint_skips_primary_that_already_signed() {
    new_test_ext().execute_with(|| {
        let (bucket_id, commitment) = setup_signed_checkpoint();
        setup_added_primary(3, 1, bucket_id, 50, 100);

        // Provider 2 already signed, so its invalid signature is not verified.
        let other_commitment = Commitment {
            mmr_root: H256::repeat_byte(0xCD),
            ..commitment
        };
        assert_ok!(StorageProvider::extend_checkpoint(
            RuntimeOrigin::signed(1),
            bucket_id,
            vec![
                (2, sign_commitment_by(2, bucket_id, other_commitment)),
                (3, sign_commitment_by(3, bucket_id, commitment)),
            ]
            .try_into()
            .unwrap(),
        ));
        System::assert_last_event(
            Event::BucketCheckpointed {
                bucket_id,
                commitment,
                providers: vec![3],
            }
            .into(),
        );
        let snapshot = Buckets::<Test>::get(bucket_id).unwrap().snapshot.unwrap();
        assert!(snapshot.primary_signers[0]);
        assert!(snapshot.primary_signers[1]);
    });
}

#[test]
fn checkpoint_fails_without_signatures() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);

        assert_noop!(
            StorageProvider::checkpoint(
                RuntimeOrigin::signed(1),
                bucket_id,
                Commitment {
                    mmr_root: H256::repeat_byte(0xAA),
                    start_seq: 0,
                    leaf_count: 10,
                },
                Default::default(),
            ),
            Error::<Test>::InsufficientSignatures
        );
    });
}

#[test]
fn extend_checkpoint_skips_duplicate_signer_in_same_call() {
    new_test_ext().execute_with(|| {
        let (bucket_id, commitment) = setup_signed_checkpoint();
        setup_added_primary(3, 1, bucket_id, 50, 100);

        // The first entry sets provider 3's bit, so the second (invalid) entry
        // is skipped without verification.
        let other_commitment = Commitment {
            mmr_root: H256::repeat_byte(0xCD),
            ..commitment
        };
        assert_ok!(StorageProvider::extend_checkpoint(
            RuntimeOrigin::signed(1),
            bucket_id,
            vec![
                (3, sign_commitment_by(3, bucket_id, commitment)),
                (3, sign_commitment_by(3, bucket_id, other_commitment)),
            ]
            .try_into()
            .unwrap(),
        ));
        System::assert_last_event(
            Event::BucketCheckpointed {
                bucket_id,
                commitment,
                providers: vec![3],
            }
            .into(),
        );
        let snapshot = Buckets::<Test>::get(bucket_id).unwrap().snapshot.unwrap();
        assert!(snapshot.primary_signers[1]);
    });
}

#[test]
fn zero_min_providers_in_state_still_needs_one_signature() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);
        // A bucket written before `min_providers = 0` was rejected.
        Buckets::<Test>::mutate(bucket_id, |b| b.as_mut().unwrap().min_providers = 0);

        assert_noop!(
            StorageProvider::checkpoint(
                RuntimeOrigin::signed(1),
                bucket_id,
                Commitment {
                    mmr_root: H256::repeat_byte(0xAA),
                    start_seq: 0,
                    leaf_count: 10,
                },
                Default::default(),
            ),
            Error::<Test>::InsufficientSignatures
        );

        // Nor can it freeze a snapshot no provider signed.
        Buckets::<Test>::mutate(bucket_id, |b| {
            b.as_mut().unwrap().snapshot = Some(BucketSnapshot {
                commitment: Commitment {
                    mmr_root: H256::repeat_byte(0xAA),
                    start_seq: 0,
                    leaf_count: 10,
                },
                checkpoint_block: 1,
                primary_signers: bitvec::bitvec![u8, Lsb0; 0],
            });
        });
        assert_noop!(
            StorageProvider::freeze_bucket(RuntimeOrigin::signed(1), bucket_id),
            Error::<Test>::MinProvidersNotMet
        );
    });
}

#[test]
fn one_provider_repeating_its_signature_does_not_meet_min_providers() {
    new_test_ext().execute_with(|| {
        System::set_block_number(1);
        register_provider(2, 200);
        register_provider(3, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);
        setup_added_primary(3, 1, bucket_id, 50, 200);
        assert_ok!(StorageProvider::set_min_providers(
            RuntimeOrigin::signed(1),
            bucket_id,
            2
        ));
        let commitment = Commitment {
            mmr_root: H256::repeat_byte(0xAA),
            start_seq: 0,
            leaf_count: 10,
        };
        let same_provider_twice = sign_commitment(bucket_id, commitment, &[2, 2]);
        let both_providers = sign_commitment(bucket_id, commitment, &[2, 3]);

        assert_noop!(
            StorageProvider::checkpoint(
                RuntimeOrigin::signed(1),
                bucket_id,
                commitment,
                same_provider_twice,
            ),
            Error::<Test>::InsufficientSignatures
        );

        assert_ok!(StorageProvider::checkpoint(
            RuntimeOrigin::signed(1),
            bucket_id,
            commitment,
            both_providers,
        ));
        System::assert_last_event(
            Event::BucketCheckpointed {
                bucket_id,
                commitment,
                providers: vec![2, 3],
            }
            .into(),
        );
    });
}

#[test]
fn checkpoint_event_lists_a_repeated_signer_once() {
    new_test_ext().execute_with(|| {
        System::set_block_number(1);
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);
        let commitment = Commitment {
            mmr_root: H256::repeat_byte(0xAA),
            start_seq: 0,
            leaf_count: 10,
        };

        assert_ok!(StorageProvider::checkpoint(
            RuntimeOrigin::signed(1),
            bucket_id,
            commitment,
            sign_commitment(bucket_id, commitment, &[2, 2]),
        ));

        System::assert_last_event(
            Event::BucketCheckpointed {
                bucket_id,
                commitment,
                providers: vec![2],
            }
            .into(),
        );
    });
}

/// Create bucket 0 with admin 1 and primary provider 2.
fn setup_signed_bucket() {
    register_provider(2, 200);
    assert_eq!(setup_agreement(2, 1, 50, 200), 0);
}

/// Submit a checkpoint for bucket 0 as account 1 (admin), signed by provider 2.
fn checkpoint_range(root: u8, start_seq: u64, leaf_count: u64) -> sp_runtime::DispatchResult {
    let commitment = Commitment {
        mmr_root: H256::repeat_byte(root),
        start_seq,
        leaf_count,
    };
    StorageProvider::checkpoint(
        RuntimeOrigin::signed(1),
        0,
        commitment,
        sign_commitment(0, commitment, &[2]),
    )
}

#[test]
fn checkpoint_rejects_end_moving_back() {
    new_test_ext().execute_with(|| {
        setup_signed_bucket();
        assert_ok!(checkpoint_range(0xAA, 0, 20));

        // 0..20 then 0..10: the end moves back from 20 to 10.
        assert_noop!(
            checkpoint_range(0xBB, 0, 10),
            Error::<Test>::SnapshotNotForward
        );
    });
}

#[test]
fn checkpoint_rejects_start_moving_back() {
    new_test_ext().execute_with(|| {
        setup_signed_bucket();
        assert_ok!(checkpoint_range(0xAA, 4, 16));

        // 4..20 then 1..25: the end advances, but the start moves back from 4 to 1.
        assert_noop!(
            checkpoint_range(0xBB, 1, 24),
            Error::<Test>::SnapshotNotForward
        );
    });
}

#[test]
fn checkpoint_on_frozen_bucket_rejects_start_moving_forward() {
    new_test_ext().execute_with(|| {
        setup_signed_bucket();
        assert_ok!(checkpoint_range(0xAA, 4, 16));
        assert_ok!(StorageProvider::freeze_bucket(RuntimeOrigin::signed(1), 0));

        // Frozen at start 4. 6..25 deletes leaves 4 and 5 from a frozen bucket.
        assert_noop!(
            checkpoint_range(0xBB, 6, 19),
            Error::<Test>::SnapshotViolatesFrozen
        );
    });
}

#[test]
fn checkpoint_rejects_same_range() {
    new_test_ext().execute_with(|| {
        setup_signed_bucket();
        assert_ok!(checkpoint_range(0xAA, 0, 20));

        // 0..20 again with a different root: no new leaves, rewritten content.
        assert_noop!(
            checkpoint_range(0xBB, 0, 20),
            Error::<Test>::SnapshotNotForward
        );
        // The same commitment again adds nothing either.
        assert_noop!(
            checkpoint_range(0xAA, 0, 20),
            Error::<Test>::SnapshotNotForward
        );
    });
}

#[test]
fn checkpoint_accepts_append() {
    new_test_ext().execute_with(|| {
        setup_signed_bucket();
        assert_ok!(checkpoint_range(0xAA, 0, 20));
        assert_ok!(checkpoint_range(0xBB, 0, 25));

        let commitment = Buckets::<Test>::get(0)
            .unwrap()
            .snapshot
            .unwrap()
            .commitment;
        assert_eq!((commitment.start_seq, commitment.leaf_count), (0, 25));
    });
}

#[test]
fn checkpoint_accepts_deletion_that_keeps_the_end() {
    new_test_ext().execute_with(|| {
        setup_signed_bucket();
        assert_ok!(checkpoint_range(0xAA, 0, 15));

        // Deleting leaves 0..10 moves the start forward and keeps the end at 15.
        assert_ok!(checkpoint_range(0xBB, 10, 5));
        // After the deletion the end still must not move back.
        assert_noop!(
            checkpoint_range(0xCC, 12, 2),
            Error::<Test>::SnapshotNotForward
        );
        // Deleting every leaf leaves an empty range that ends at 15. An empty
        // MMR has the zero root.
        assert_ok!(checkpoint_range(0x00, 15, 0));
    });
}

#[test]
fn checkpoint_accepts_deletion_with_append() {
    new_test_ext().execute_with(|| {
        setup_signed_bucket();
        assert_ok!(checkpoint_range(0xAA, 0, 15));

        // 0..15 then 10..20: leaves 0..10 deleted and five new leaves appended.
        assert_ok!(checkpoint_range(0xBB, 10, 10));
    });
}

#[test]
fn checkpoint_on_frozen_bucket_accepts_append_only() {
    new_test_ext().execute_with(|| {
        setup_signed_bucket();
        assert_ok!(checkpoint_range(0xAA, 4, 16));
        assert_ok!(StorageProvider::freeze_bucket(RuntimeOrigin::signed(1), 0));

        assert_ok!(checkpoint_range(0xBB, 4, 21));
        // The frozen start is kept, but the end does not advance.
        assert_noop!(
            checkpoint_range(0xCC, 4, 21),
            Error::<Test>::SnapshotNotForward
        );
    });
}

/// A provider's signature counts only for its own agreement on this chain.
#[test]
fn checkpoint_rejects_a_signature_for_another_agreement_or_chain() {
    use codec::Encode;
    use sp_core::Pair as _;
    use storage_primitives::{AgreementId, CommitmentPayload};

    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 100);
        let commitment = Commitment {
            mmr_root: H256::repeat_byte(0xAB),
            start_seq: 0,
            leaf_count: 10,
        };
        let submit = |signature| {
            StorageProvider::checkpoint(
                RuntimeOrigin::signed(1),
                bucket_id,
                commitment,
                vec![(2, signature)].try_into().unwrap(),
            )
        };

        assert_noop!(
            submit(sign_commitment_under(
                2,
                bucket_id,
                AgreementId(1),
                commitment
            )),
            Error::<Test>::InvalidSignature
        );

        let other_chain = CommitmentPayload::new(
            H256::repeat_byte(0x01),
            bucket_id,
            agreement_id_of(2, bucket_id),
            commitment,
        );
        assert_noop!(
            submit(sp_runtime::MultiSignature::Sr25519(
                provider_signer(2).sign(&other_chain.encode())
            )),
            Error::<Test>::InvalidSignature
        );

        assert_ok!(submit(sign_commitment_by(2, bucket_id, commitment)));
    });
}

/// A late signer signs under its own agreement id, not under the id of a
/// provider that already signed.
#[test]
fn extend_checkpoint_rejects_a_signature_under_another_agreement_id() {
    new_test_ext().execute_with(|| {
        let (bucket_id, commitment) = setup_signed_checkpoint();
        setup_added_primary(3, 1, bucket_id, 50, 100);
        let extend = |signature| {
            StorageProvider::extend_checkpoint(
                RuntimeOrigin::signed(1),
                bucket_id,
                vec![(3, signature)].try_into().unwrap(),
            )
        };

        assert_noop!(
            extend(sign_commitment_under(
                3,
                bucket_id,
                agreement_id_of(2, bucket_id),
                commitment
            )),
            Error::<Test>::InvalidSignature
        );
        assert_ok!(extend(sign_commitment_by(3, bucket_id, commitment)));
    });
}

/// Only a bucket admin can raise `start_seq`: a writer cannot, also on the
/// first checkpoint, and a provider that is no member gets
/// `NotBucketWriter` first.
#[test]
fn only_an_admin_can_raise_start_seq() {
    new_test_ext().execute_with(|| {
        System::set_block_number(1);
        register_provider(2, 200);
        assert_eq!(setup_agreement(2, 1, 50, 200), 0);
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            5,
            Role::Writer
        ));

        // No snapshot yet counts as `start_seq` 0.
        let jump = Commitment {
            mmr_root: H256::repeat_byte(0xAB),
            start_seq: 1000,
            leaf_count: 0,
        };
        assert_noop!(
            StorageProvider::checkpoint(
                RuntimeOrigin::signed(5),
                0,
                jump,
                sign_commitment(0, jump, &[2])
            ),
            Error::<Test>::NotBucketAdmin
        );

        // A writer can append with the same start.
        let first = Commitment {
            mmr_root: H256::repeat_byte(0xAA),
            start_seq: 0,
            leaf_count: 15,
        };
        assert_ok!(StorageProvider::checkpoint(
            RuntimeOrigin::signed(5),
            0,
            first,
            sign_commitment(0, first, &[2])
        ));

        let deletion = Commitment {
            mmr_root: H256::repeat_byte(0xBB),
            start_seq: 10,
            leaf_count: 5,
        };
        assert_noop!(
            StorageProvider::checkpoint(
                RuntimeOrigin::signed(5),
                0,
                deletion,
                sign_commitment(0, deletion, &[2])
            ),
            Error::<Test>::NotBucketAdmin
        );
        assert_noop!(
            StorageProvider::checkpoint(
                RuntimeOrigin::signed(2),
                0,
                deletion,
                sign_commitment(0, deletion, &[2])
            ),
            Error::<Test>::NotBucketWriter
        );
        assert_ok!(StorageProvider::checkpoint(
            RuntimeOrigin::signed(1),
            0,
            deletion,
            sign_commitment(0, deletion, &[2])
        ));
    });
}

/// The admin rule compares against the snapshot's `start_seq`, not 0:
/// after a deletion a writer appends at the snapshot's start, also when
/// the deletion left no leaves, and cannot raise the start.
#[test]
fn a_writer_appends_at_the_snapshot_start_after_a_deletion() {
    new_test_ext().execute_with(|| {
        System::set_block_number(1);
        register_provider(2, 200);
        assert_eq!(setup_agreement(2, 1, 50, 200), 0);
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            5,
            Role::Writer
        ));
        let checkpoint = |who: u64, start_seq: u64, leaf_count: u64| {
            let commitment = Commitment {
                mmr_root: H256::repeat_byte(leaf_count as u8),
                start_seq,
                leaf_count,
            };
            StorageProvider::checkpoint(
                RuntimeOrigin::signed(who),
                0,
                commitment,
                sign_commitment(0, commitment, &[2]),
            )
        };

        // The admin's first checkpoint starts at seq 10.
        assert_ok!(checkpoint(1, 10, 5));
        assert_ok!(checkpoint(5, 10, 6));
        assert_noop!(checkpoint(5, 11, 6), Error::<Test>::NotBucketAdmin);

        // The admin deletes every leaf.
        assert_ok!(checkpoint(1, 16, 0));
        assert_ok!(checkpoint(5, 16, 3));
        assert_noop!(checkpoint(5, 17, 3), Error::<Test>::NotBucketAdmin);
    });
}
