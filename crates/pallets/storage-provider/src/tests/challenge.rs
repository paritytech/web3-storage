// SPDX-License-Identifier: Apache-2.0

use super::*;
use sp_core::H256;
use sp_runtime::transaction_validity::{
    InvalidTransaction, TransactionSource, TransactionValidityError, ValidTransaction,
};
use storage_primitives::{ChunkLocation, Commitment, Role};

/// Setup: register provider, create agreement, and insert a snapshot with provider signed.
pub(super) fn setup_with_snapshot(provider: u64, client: u64) -> u64 {
    register_provider(provider, 200);
    let bucket_id = setup_agreement(provider, client, 50, 200);

    // Insert a snapshot where the provider has signed
    Buckets::<Test>::mutate(bucket_id, |maybe_bucket| {
        if let Some(bucket) = maybe_bucket {
            bucket.snapshot = Some(BucketSnapshot {
                commitment: Commitment {
                    mmr_root: H256::repeat_byte(0xAB),
                    start_seq: 0,
                    leaf_count: 10,
                },
                checkpoint_block: 1,
                primary_signers: bitvec::bitvec![u8, Lsb0; 1], // bit 0 set = provider at index 0 signed
            });
        }
    });

    bucket_id
}

/// Setup at block 1: provider 2 with price 1 and a bucket owned by account 1
/// with an escrow of 1000 and `expires_at` 101. Provider 2 signed the
/// bucket's snapshot of 11 leaves.
pub(super) fn setup_priced_with_snapshot() -> u64 {
    frame_system::Pallet::<Test>::set_block_number(1);
    priced_provider(2, 200);
    let bucket_id = setup_agreement(2, 1, 10, 100);
    advance_snapshot_root(bucket_id);
    bucket_id
}

/// The commitment that `challenge_offchain_past_snapshot` challenges: seq
/// 0..11 with the root of the snapshot that `setup_with_snapshot` inserts.
const OFFCHAIN_COMMITMENT: Commitment = Commitment {
    mmr_root: H256::repeat_byte(0xAB),
    start_seq: 0,
    leaf_count: 11,
};

/// Open an off-chain challenge by `challenger` on seq 10 of
/// `OFFCHAIN_COMMITMENT`, signed by `provider`. The snapshot that
/// `setup_with_snapshot` inserts ends at seq 10, so the leaf is past its end.
pub(super) fn challenge_offchain_past_snapshot(
    challenger: u64,
    bucket_id: u64,
    provider: u64,
) -> sp_runtime::DispatchResult {
    StorageProvider::challenge_offchain(
        RuntimeOrigin::signed(challenger),
        bucket_id,
        provider,
        agreement_id_of(provider, bucket_id),
        OFFCHAIN_COMMITMENT,
        ChunkLocation {
            leaf_index: 10,
            chunk_index: 0,
        },
        sign_commitment_by(provider, bucket_id, OFFCHAIN_COMMITMENT),
    )
}

/// Replace a bucket's snapshot with one that has a different root and covers
/// seq 0..11. A challenge that `challenge_offchain_past_snapshot` opened can
/// then be answered with `Superseded`: its seq 10 is in the new snapshot's
/// range and its root differs from the new one.
pub(super) fn advance_snapshot_root(bucket_id: u64) {
    Buckets::<Test>::mutate(bucket_id, |maybe_bucket| {
        let bucket = maybe_bucket.as_mut().expect("bucket exists");
        bucket.snapshot = Some(BucketSnapshot {
            commitment: Commitment {
                mmr_root: H256::repeat_byte(0xCD),
                start_seq: 0,
                leaf_count: 11,
            },
            checkpoint_block: 1,
            primary_signers: bitvec::bitvec![u8, Lsb0; 1],
        });
    });
}

#[test]
fn provider_cannot_challenge_itself() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);

        // Every challenge mode funnels through `create_challenge`, so one
        // mode covers the guard.
        assert_noop!(
            StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(2),
                bucket_id,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ),
            Error::<Test>::SelfChallenge
        );
    });
}

#[test]
fn challenge_checkpoint_works() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);

        let challenger_balance_before = Balances::free_balance(3);

        assert_ok!(StorageProvider::challenge_checkpoint(
            RuntimeOrigin::signed(3),
            bucket_id,
            2,
            ChunkLocation {
                leaf_index: 0,
                chunk_index: 0,
            },
        ));

        // Challenge deposit (100) should be reserved
        assert_eq!(Balances::free_balance(3), challenger_balance_before - 100);

        // Challenge should exist at deadline = current_block(1) + ChallengeTimeout(100) = 101,
        // at stable index 0 (first challenge allocated for this deadline).
        let challenge = Challenges::<Test>::get(101, 0).unwrap();
        assert_eq!(challenge.provider, 2);
        assert_eq!(challenge.challenger, 3);
        assert_eq!(Challenges::<Test>::iter_prefix(101).count(), 1);
    });
}

#[test]
fn challenge_checkpoint_fails_expired_agreement() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        // Agreement opened at block 1 with duration 200 → expires_at == 201.
        let bucket_id = setup_with_snapshot(2, 1);

        // Past the agreement's expiry: challengeability tracks genuine
        // obligation, so an expired (unswept) checkpoint can no longer be
        // challenged.
        frame_system::Pallet::<Test>::set_block_number(202);
        assert_noop!(
            StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                bucket_id,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0
                }
            ),
            Error::<Test>::AgreementExpired
        );
    });
}

#[test]
fn challenge_checkpoint_fails_no_snapshot() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);

        // No snapshot inserted
        assert_noop!(
            StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                bucket_id,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0
                }
            ),
            Error::<Test>::NoSnapshot
        );
    });
}

#[test]
fn challenge_checkpoint_fails_provider_not_signed() {
    new_test_ext().execute_with(|| {
        // Register two providers
        register_provider(2, 200);
        register_provider(3, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);

        setup_added_primary(3, 1, bucket_id, 50, 200);

        // Insert snapshot where only provider at index 0 (account 2) signed
        Buckets::<Test>::mutate(bucket_id, |maybe_bucket| {
            if let Some(bucket) = maybe_bucket {
                bucket.snapshot = Some(BucketSnapshot {
                    commitment: Commitment {
                        mmr_root: H256::repeat_byte(0xAB),
                        start_seq: 0,
                        leaf_count: 10,
                    },
                    checkpoint_block: 1,
                    primary_signers: bitvec::bitvec![u8, Lsb0; 1, 0], // only bit 0 set
                });
            }
        });

        // Challenge provider 3 (at index 1, not signed) should fail
        assert_noop!(
            StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(4),
                bucket_id,
                3,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0
                }
            ),
            Error::<Test>::ProviderNotInSnapshot
        );
    });
}

#[test]
fn challenge_offchain_fails_no_agreement() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        create_bucket(1, 1);

        assert_noop!(
            StorageProvider::challenge_offchain(
                RuntimeOrigin::signed(3),
                0,
                2,
                agreement_id_of(2, 0),
                Commitment {
                    mmr_root: H256::repeat_byte(0xAB),
                    start_seq: 0,
                    leaf_count: 0,
                },
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
                sp_runtime::MultiSignature::Sr25519([0u8; 64].into()),
            ),
            Error::<Test>::AgreementNotFound
        );
    });
}

#[test]
fn challenge_replica_fails_not_replica() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);

        // Provider 2 has a Primary agreement, not Replica
        assert_noop!(
            StorageProvider::challenge_replica(
                RuntimeOrigin::signed(3),
                bucket_id,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0
                }
            ),
            Error::<Test>::NotReplica
        );
    });
}

#[test]
fn respond_to_challenge_fails_not_provider() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);

        assert_ok!(StorageProvider::challenge_checkpoint(
            RuntimeOrigin::signed(3),
            bucket_id,
            2,
            ChunkLocation {
                leaf_index: 0,
                chunk_index: 0,
            },
        ));

        let challenge_id = ChallengeId {
            deadline: 101, // block 1 + ChallengeTimeout(100)
            index: 0,
        };

        // Account 4 is not the challenged provider
        assert_noop!(
            StorageProvider::respond_to_challenge(
                RuntimeOrigin::signed(4),
                challenge_id,
                crate::ChallengeResponse::Superseded,
            ),
            Error::<Test>::NotChallengeProvider
        );
    });
}

#[test]
fn respond_to_challenge_superseded_works() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);

        // Off-chain challenge on seq 10, past the end of the snapshot (0..10).
        assert_ok!(challenge_offchain_past_snapshot(3, bucket_id, 2));

        let challenge_id = ChallengeId {
            deadline: 101,
            index: 0,
        };

        // A later checkpoint with another root covers the challenged seq 10.
        advance_snapshot_root(bucket_id);

        assert_ok!(StorageProvider::respond_to_challenge(
            RuntimeOrigin::signed(2),
            challenge_id,
            crate::ChallengeResponse::Superseded,
        ));

        // Challenge should be removed
        assert!(Challenges::<Test>::get(101, 0).is_none());
    });
}

#[test]
fn challenge_slashes_provider_on_timeout() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);

        let provider_stake_before = Providers::<Test>::get(2).unwrap().stake;

        assert_ok!(StorageProvider::challenge_checkpoint(
            RuntimeOrigin::signed(3),
            bucket_id,
            2,
            ChunkLocation {
                leaf_index: 0,
                chunk_index: 0,
            },
        ));

        // Challenge deadline = block 1 + ChallengeTimeout(100) = 101. Nothing
        // happens until someone resolves the expired challenge.
        System::set_block_number(102);
        assert_eq!(
            Providers::<Test>::get(2).unwrap().stake,
            provider_stake_before
        );
        assert_ok!(StorageProvider::resolve_expired_challenge(
            RuntimeOrigin::signed(3),
            ChallengeId {
                deadline: 101,
                index: 0,
            }
        ));

        let provider = Providers::<Test>::get(2).unwrap();
        assert!(provider.stake < provider_stake_before);
        assert_eq!(provider.stats.challenges_failed, 1);
    });
}

/// Resolving an expired challenge refunds the challenger, removes the
/// challenge and emits `ChallengeSlashed` even when the provider record is
/// missing.
#[test]
fn resolve_expired_challenge_refunds_challenger_without_provider_record() {
    new_test_ext().execute_with(|| {
        System::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);

        assert_ok!(StorageProvider::challenge_checkpoint(
            RuntimeOrigin::signed(3),
            bucket_id,
            2,
            ChunkLocation {
                leaf_index: 0,
                chunk_index: 0,
            },
        ));
        assert!(held(HoldReason::ChallengeDeposit, 3) > 0);

        // No extrinsic removes the record while a challenge is open; remove
        // it directly.
        Providers::<Test>::remove(2);

        System::set_block_number(102);
        assert_ok!(StorageProvider::resolve_expired_challenge(
            RuntimeOrigin::signed(3),
            ChallengeId {
                deadline: 101,
                index: 0,
            }
        ));
        assert_eq!(held(HoldReason::ChallengeDeposit, 3), 0);
        assert!(Challenges::<Test>::get(101, 0).is_none());
        assert_eq!(pending_challenges(2), 0);
        System::assert_has_event(
            Event::<Test>::ChallengeSlashed {
                challenge_id: ChallengeId {
                    deadline: 101,
                    index: 0,
                },
                provider: 2,
                slashed_amount: 0,
            }
            .into(),
        );
    });
}

/// The fee split measures the response time from the stored creation block,
/// so changing `ChallengeTimeout` while a challenge is open does not change
/// its split.
#[test]
fn cost_split_ignores_challenge_timeout_change() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket_id,
            3,
            Role::Reader,
        ));
        let challenger_balance_before = Balances::free_balance(3);

        assert_ok!(challenge_offchain_past_snapshot(3, bucket_id, 2));
        let challenge_id = ChallengeId {
            deadline: 101,
            index: 0,
        };
        assert_eq!(Challenges::<Test>::get(101, 0).unwrap().created_at, 1);

        // Respond five blocks later: response time 5, challenger pays 80%.
        // Deriving the creation block as `deadline - ChallengeTimeout` would
        // give 101 - 50 = 51, a response time of 0 and a 90% split.
        crate::mock::ChallengeTimeout::set(50);
        run_to_block(6);
        advance_snapshot_root(bucket_id);
        assert_ok!(StorageProvider::respond_to_challenge(
            RuntimeOrigin::signed(2),
            challenge_id,
            crate::ChallengeResponse::Superseded,
        ));

        assert_eq!(Balances::free_balance(3), challenger_balance_before - 80);
        assert!(frame_system::Pallet::<Test>::events()
            .iter()
            .any(|r| matches!(
                r.event,
                RuntimeEvent::StorageProvider(crate::Event::ChallengeDefended {
                    response_time_blocks: 5,
                    ..
                })
            )));
    });
}

// An out-of-range `Superseded` claim is covered by
// `challenge_tests::respond_with_bogus_superseded_claim_is_rejected`.

#[test]
fn respond_to_challenge_superseded_cost_split_block_1() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);

        // Authorize the challenger (Reader member): the split table applies
        // only to the authorized tier — a public stranger pays 100%.
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket_id,
            3,
            Role::Reader,
        ));

        // Treasury account is 999 in the mock (TestTreasury).
        const TREASURY: u64 = 999;

        let challenger_balance_before = Balances::free_balance(3);
        let provider_balance_before = Balances::free_balance(2);
        let provider_stake_before = Providers::<Test>::get(2).unwrap().stake;
        let treasury_balance_before = Balances::free_balance(TREASURY);
        let total_issuance_before = Balances::total_issuance();

        assert_ok!(challenge_offchain_past_snapshot(3, bucket_id, 2));

        let challenge_id = ChallengeId {
            deadline: 101,
            index: 0,
        };

        // Respond at block 2 → response_time = 2 - (101-100) = 2 - 1 = 1
        run_to_block(2);

        advance_snapshot_root(bucket_id);

        assert_ok!(StorageProvider::respond_to_challenge(
            RuntimeOrigin::signed(2),
            challenge_id,
            crate::ChallengeResponse::Superseded,
        ));

        // Block 1: challenger 90%, provider 10%
        // deposit = 100, challenger_cost = 90, provider_cost = 10
        // Challenger gets unreserved (100 - 90) = 10 back
        assert_eq!(Balances::free_balance(3), challenger_balance_before - 90);

        // No deposit stays stuck in the challenger's reserved balance.
        assert_eq!(Balances::reserved_balance(3), 0);

        // The forfeited challenger_cost (90) is repatriated to the provider's
        // free balance as compensation for responding.
        assert_eq!(Balances::free_balance(2), provider_balance_before + 90);

        // A valid response never touches the provider's stake: the provider
        // bears its 10% share by not being reimbursed for it.
        let provider_stake_after = Providers::<Test>::get(2).unwrap().stake;
        assert_eq!(provider_stake_after, provider_stake_before);

        // Nothing flows to the Treasury on a defense.
        assert_eq!(Balances::free_balance(TREASURY), treasury_balance_before);

        // The repatriated challenger_cost is an internal transfer: total
        // issuance is unchanged.
        assert_eq!(Balances::total_issuance(), total_issuance_before);

        // The defense is counted, at resolution, under the authorized tier.
        let stats = Providers::<Test>::get(2).unwrap().stats;
        assert_eq!(stats.challenges_received_authorized, 1);
        assert_eq!(stats.challenges_received_public, 0);

        // Challenge-defense payouts don't count as lifetime revenue: that
        // money is a deterrent fee, not payment for storage service.
        assert_eq!(stats.lifetime_revenue, 0);
    });
}

#[test]
fn respond_to_challenge_superseded_cost_split_block_5() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);

        // Authorize the challenger (Reader member): the split table applies
        // only to the authorized tier — a public stranger pays 100%.
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket_id,
            3,
            Role::Reader,
        ));

        let challenger_balance_before = Balances::free_balance(3);
        let provider_stake_before = Providers::<Test>::get(2).unwrap().stake;

        assert_ok!(challenge_offchain_past_snapshot(3, bucket_id, 2));

        let challenge_id = ChallengeId {
            deadline: 101,
            index: 0,
        };

        // Respond at block 6 → response_time = 6 - 1 = 5
        // Blocks 2-5: challenger 80%, provider 20%
        run_to_block(6);

        advance_snapshot_root(bucket_id);

        assert_ok!(StorageProvider::respond_to_challenge(
            RuntimeOrigin::signed(2),
            challenge_id,
            crate::ChallengeResponse::Superseded,
        ));

        // challenger_cost = 80, provider_cost = 20
        assert_eq!(Balances::free_balance(3), challenger_balance_before - 80);
        // Stake untouched: the provider bears its share by not being
        // reimbursed for it.
        let provider_stake_after = Providers::<Test>::get(2).unwrap().stake;
        assert_eq!(provider_stake_after, provider_stake_before);
    });
}

#[test]
fn respond_to_challenge_superseded_cost_split_block_24() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);

        // Authorize the challenger (Reader member): the split table applies
        // only to the authorized tier — a public stranger pays 100%.
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket_id,
            3,
            Role::Reader,
        ));

        let challenger_balance_before = Balances::free_balance(3);
        let provider_stake_before = Providers::<Test>::get(2).unwrap().stake;

        assert_ok!(challenge_offchain_past_snapshot(3, bucket_id, 2));

        let challenge_id = ChallengeId {
            deadline: 101,
            index: 0,
        };

        // Respond at block 25 → response_time = 25 - 1 = 24
        // Blocks 6-24: challenger 70%, provider 30%
        run_to_block(25);

        advance_snapshot_root(bucket_id);

        assert_ok!(StorageProvider::respond_to_challenge(
            RuntimeOrigin::signed(2),
            challenge_id,
            crate::ChallengeResponse::Superseded,
        ));

        // challenger_cost = 70, provider_cost = 30
        assert_eq!(Balances::free_balance(3), challenger_balance_before - 70);
        // Stake untouched: the provider bears its share by not being
        // reimbursed for it.
        let provider_stake_after = Providers::<Test>::get(2).unwrap().stake;
        assert_eq!(provider_stake_after, provider_stake_before);
    });
}

#[test]
fn respond_to_challenge_superseded_cost_split_block_95() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);

        // Authorize the challenger (Reader member): the split table applies
        // only to the authorized tier — a public stranger pays 100%.
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket_id,
            3,
            Role::Reader,
        ));

        let challenger_balance_before = Balances::free_balance(3);
        let provider_stake_before = Providers::<Test>::get(2).unwrap().stake;

        assert_ok!(challenge_offchain_past_snapshot(3, bucket_id, 2));

        let challenge_id = ChallengeId {
            deadline: 101,
            index: 0,
        };

        // Respond at block 96 → response_time = 96 - 1 = 95
        // Blocks 25-95: challenger 60%, provider 40%
        run_to_block(96);

        advance_snapshot_root(bucket_id);

        assert_ok!(StorageProvider::respond_to_challenge(
            RuntimeOrigin::signed(2),
            challenge_id,
            crate::ChallengeResponse::Superseded,
        ));

        // challenger_cost = 60, provider_cost = 40
        assert_eq!(Balances::free_balance(3), challenger_balance_before - 60);
        // Stake untouched: the provider bears its share by not being
        // reimbursed for it.
        let provider_stake_after = Providers::<Test>::get(2).unwrap().stake;
        assert_eq!(provider_stake_after, provider_stake_before);
    });
}

#[test]
fn respond_to_challenge_superseded_cost_split_block_96_plus() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);

        // Authorize the challenger (Reader member): the split table applies
        // only to the authorized tier — a public stranger pays 100%.
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            bucket_id,
            3,
            Role::Reader,
        ));

        let challenger_balance_before = Balances::free_balance(3);
        let provider_balance_before = Balances::free_balance(2);
        let provider_stake_before = Providers::<Test>::get(2).unwrap().stake;

        assert_ok!(challenge_offchain_past_snapshot(3, bucket_id, 2));

        let challenge_id = ChallengeId {
            deadline: 101,
            index: 0,
        };

        // Respond at block 100 → response_time = 100 - 1 = 99
        // Blocks 96+: challenger 50%, provider 50%
        run_to_block(100);

        advance_snapshot_root(bucket_id);

        assert_ok!(StorageProvider::respond_to_challenge(
            RuntimeOrigin::signed(2),
            challenge_id,
            crate::ChallengeResponse::Superseded,
        ));

        // challenger_cost = 50, provider_cost = 50
        assert_eq!(Balances::free_balance(3), challenger_balance_before - 50);

        // No deposit stays stuck in the challenger's reserved balance.
        assert_eq!(Balances::reserved_balance(3), 0);

        // The forfeited challenger_cost (50) is repatriated to the provider's
        // free balance as compensation for responding.
        assert_eq!(Balances::free_balance(2), provider_balance_before + 50);

        // Stake untouched: the provider bears its share by not being
        // reimbursed for it.
        let provider_stake_after = Providers::<Test>::get(2).unwrap().stake;
        assert_eq!(provider_stake_after, provider_stake_before);
    });
}

/// Two challenges at one deadline are resolved one at a time; resolving the
/// first leaves the second addressable at its own index.
#[test]
fn two_challenges_same_deadline_resolve_independently() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);

        // Setup two providers with agreements
        register_provider(2, 200);
        register_provider(3, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);

        setup_added_primary(3, 1, bucket_id, 50, 200);

        // Insert snapshot where both providers signed
        Buckets::<Test>::mutate(bucket_id, |maybe_bucket| {
            if let Some(bucket) = maybe_bucket {
                bucket.snapshot = Some(BucketSnapshot {
                    commitment: Commitment {
                        mmr_root: H256::repeat_byte(0xAB),
                        start_seq: 0,
                        leaf_count: 10,
                    },
                    checkpoint_block: 1,
                    primary_signers: bitvec::bitvec![u8, Lsb0; 1, 1], // bits 0 and 1 set
                });
            }
        });

        // Challenge both providers — both expire at same deadline
        assert_ok!(StorageProvider::challenge_checkpoint(
            RuntimeOrigin::signed(4),
            bucket_id,
            2,
            ChunkLocation {
                leaf_index: 0,
                chunk_index: 0,
            },
        ));
        assert_ok!(StorageProvider::challenge_checkpoint(
            RuntimeOrigin::signed(5),
            bucket_id,
            3,
            ChunkLocation {
                leaf_index: 0,
                chunk_index: 0,
            },
        ));

        // Both challenges at deadline 101, at stable indices 0 and 1.
        assert_eq!(Challenges::<Test>::iter_prefix(101).count(), 2);
        assert!(Challenges::<Test>::get(101, 0).is_some());
        assert!(Challenges::<Test>::get(101, 1).is_some());

        System::set_block_number(102);
        assert_ok!(StorageProvider::resolve_expired_challenge(
            RuntimeOrigin::signed(4),
            ChallengeId {
                deadline: 101,
                index: 0,
            }
        ));
        assert!(Challenges::<Test>::get(101, 1).is_some());
        assert_ok!(StorageProvider::resolve_expired_challenge(
            RuntimeOrigin::signed(5),
            ChallengeId {
                deadline: 101,
                index: 1,
            }
        ));

        let provider2 = Providers::<Test>::get(2).unwrap();
        assert_eq!(provider2.stake, 0);
        assert_eq!(provider2.stats.challenges_failed, 1);

        let provider3 = Providers::<Test>::get(3).unwrap();
        assert_eq!(provider3.stake, 0);
        assert_eq!(provider3.stats.challenges_failed, 1);

        // Challenges should be removed and the index allocator cleared.
        assert_eq!(Challenges::<Test>::iter_prefix(101).count(), 0);
        assert_eq!(NextChallengeIndex::<Test>::get(101), 0);
    });
}

/// Regression for the Vec-shift bug: two challenges sharing a deadline must
/// keep their original `ChallengeId.index` after a sibling is resolved.
/// Responding to the first sibling must NOT make the second one
/// unaddressable or shift it to a different index.
#[test]
fn responding_to_sibling_preserves_other_challenge_index() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);

        register_provider(2, 200);
        register_provider(3, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);
        setup_added_primary(3, 1, bucket_id, 50, 200);

        // Snapshot signed by both providers (bits 0 and 1).
        Buckets::<Test>::mutate(bucket_id, |maybe_bucket| {
            if let Some(bucket) = maybe_bucket {
                bucket.snapshot = Some(BucketSnapshot {
                    commitment: Commitment {
                        mmr_root: H256::repeat_byte(0xAB),
                        start_seq: 0,
                        leaf_count: 10,
                    },
                    checkpoint_block: 1,
                    primary_signers: bitvec::bitvec![u8, Lsb0; 1, 1],
                });
            }
        });

        // Two challenges at the SAME deadline (101): index 0 -> provider 2,
        // index 1 -> provider 3.
        assert_ok!(challenge_offchain_past_snapshot(4, bucket_id, 2));
        assert_ok!(challenge_offchain_past_snapshot(5, bucket_id, 3));
        assert_eq!(NextChallengeIndex::<Test>::get(101), 2);
        assert_eq!(Challenges::<Test>::get(101, 0).unwrap().provider, 2);
        assert_eq!(Challenges::<Test>::get(101, 1).unwrap().provider, 3);

        // Supersede the challenged root (0xAB) with a new canonical snapshot so
        // a `Superseded` defense is valid for both challenges.
        Buckets::<Test>::mutate(bucket_id, |maybe_bucket| {
            let bucket = maybe_bucket.as_mut().unwrap();
            bucket.snapshot = Some(BucketSnapshot {
                commitment: Commitment {
                    mmr_root: H256::repeat_byte(0xCD),
                    start_seq: 0,
                    leaf_count: 11,
                },
                checkpoint_block: 1,
                primary_signers: bitvec::bitvec![u8, Lsb0; 1, 1],
            });
        });

        // Respond to the FIRST sibling (index 0, provider 2).
        assert_ok!(StorageProvider::respond_to_challenge(
            RuntimeOrigin::signed(2),
            ChallengeId {
                deadline: 101,
                index: 0,
            },
            crate::ChallengeResponse::Superseded,
        ));

        // Index 0 is gone; the OTHER challenge is still at its ORIGINAL index 1
        // (the Vec layout would have shifted it down to 0 and broken this).
        assert!(Challenges::<Test>::get(101, 0).is_none());
        let sibling =
            Challenges::<Test>::get(101, 1).expect("sibling still addressable at index 1");
        assert_eq!(sibling.provider, 3);

        // The index allocator is unaffected by removal — indices are never
        // reused, so the next allocation would still be 2.
        assert_eq!(NextChallengeIndex::<Test>::get(101), 2);

        // The sibling resolves correctly by its original `ChallengeId`.
        assert_ok!(StorageProvider::respond_to_challenge(
            RuntimeOrigin::signed(3),
            ChallengeId {
                deadline: 101,
                index: 1,
            },
            crate::ChallengeResponse::Superseded,
        ));
        assert!(Challenges::<Test>::get(101, 1).is_none());
        assert_eq!(Challenges::<Test>::iter_prefix(101).count(), 0);
        // Responses leave the allocator alone; only resolving an expired
        // challenge clears it.
        assert_eq!(NextChallengeIndex::<Test>::get(101), 2);
    });
}

#[test]
fn challenge_slashes_routes_full_slash_to_treasury() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);

        // Treasury account is 999 in the mock (TestTreasury).
        const TREASURY: u64 = 999;

        let provider_stake = Providers::<Test>::get(2).unwrap().stake;
        let challenger_balance_before = Balances::free_balance(3);
        let treasury_balance_before = Balances::free_balance(TREASURY);
        let total_issuance_before = Balances::total_issuance();

        assert_ok!(StorageProvider::challenge_checkpoint(
            RuntimeOrigin::signed(3),
            bucket_id,
            2,
            ChunkLocation {
                leaf_index: 0,
                chunk_index: 0,
            },
        ));

        // Challenger deposit (100) was reserved
        assert_eq!(Balances::free_balance(3), challenger_balance_before - 100);

        System::set_block_number(102);
        assert_ok!(StorageProvider::resolve_expired_challenge(
            RuntimeOrigin::signed(3),
            ChallengeId {
                deadline: 101,
                index: 0,
            }
        ));

        // Per the design the challenger receives NO reward — only their
        // deposit back — so their free balance returns to where it started.
        assert_eq!(Balances::free_balance(3), challenger_balance_before);

        // The entire slashed amount is routed to the Treasury (not burned,
        // not shared with the challenger).
        assert_eq!(
            Balances::free_balance(TREASURY),
            treasury_balance_before + provider_stake
        );

        // Slash + resolve is net-zero: total issuance is unchanged (no mint,
        // no burn — the slash is moved to the Treasury, not destroyed).
        assert_eq!(Balances::total_issuance(), total_issuance_before);

        let expected_event = RuntimeEvent::StorageProvider(crate::Event::ChallengeSlashed {
            challenge_id: ChallengeId {
                deadline: 101,
                index: 0,
            },
            provider: 2,
            slashed_amount: provider_stake,
        });
        assert!(frame_system::Pallet::<Test>::events()
            .iter()
            .any(|r| r.event == expected_event));
    });
}

#[test]
fn respond_to_challenge_superseded_emits_defended_event() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);

        assert_ok!(challenge_offchain_past_snapshot(3, bucket_id, 2));

        let challenge_id = ChallengeId {
            deadline: 101,
            index: 0,
        };

        // Respond at block 2 → response_time = 1
        run_to_block(2);

        // A later checkpoint with another root covers the challenged seq 10.
        advance_snapshot_root(bucket_id);

        assert_ok!(StorageProvider::respond_to_challenge(
            RuntimeOrigin::signed(2),
            challenge_id,
            crate::ChallengeResponse::Superseded,
        ));

        // Verify ChallengeDefended event. Challenger 3 is a public stranger,
        // so the deposit reimburses the provider in full and the provider
        // bears nothing.
        let expected_event = RuntimeEvent::StorageProvider(crate::Event::ChallengeDefended {
            challenge_id,
            provider: 2,
            response_time_blocks: 1,
            challenger_cost: 100,
            provider_cost: 0,
        });
        assert!(frame_system::Pallet::<Test>::events()
            .iter()
            .any(|r| r.event == expected_event));
    });
}

// ─────────────────────────────────────────────────────────────────────────────
// Snapshot signer-bitfield re-indexing on primary-provider removal.
//
// `primary_signers` is positional: bit `i` belongs to `primary_providers[i]`.
// Removing a primary shifts every later provider down one index, so the
// bitfield must be re-indexed to match — otherwise `primary_signers[i]` is
// the wrong bit for every surviving provider after the removed one.
//
// The test builds a bucket with primaries [A, B, C] = [2, 3, 4] where only A
// and C signed (bits {0, 2}). After A is removed the ordering becomes [B, C]
// and the bitfield must report B (now index 0) as not-signed and C (now index
// 1) as signed.
// ─────────────────────────────────────────────────────────────────────────────

/// Build a bucket whose primaries are [2, 3, 4] with a snapshot in which 2 and
/// 4 signed (bits {0, 2}) but 3 did not. Returns the bucket id.
fn setup_three_primaries_snapshot() -> u64 {
    register_provider(2, 200);
    register_provider(3, 200);
    register_provider(4, 200);
    let bucket_id = setup_agreement(2, 1, 50, 200);
    setup_added_primary(3, 1, bucket_id, 50, 200);
    setup_added_primary(4, 1, bucket_id, 50, 200);

    Buckets::<Test>::mutate(bucket_id, |maybe_bucket| {
        let bucket = maybe_bucket.as_mut().expect("bucket exists");
        // Sanity: ordering is exactly [2, 3, 4].
        assert_eq!(bucket.primary_providers.to_vec(), vec![2, 3, 4]);
        bucket.snapshot = Some(BucketSnapshot {
            commitment: Commitment {
                mmr_root: H256::repeat_byte(0xAB),
                start_seq: 0,
                leaf_count: 10,
            },
            checkpoint_block: 1,
            // bits {0, 2} set: provider 2 (idx 0) and 4 (idx 2) signed.
            primary_signers: bitvec::bitvec![u8, Lsb0; 1, 0, 1],
        });
    });

    bucket_id
}

/// Assert that after the lead primary (2) was removed, the stored snapshot's
/// bitfield matches the new [3, 4] ordering: 3 not-signed, 4 signed.
fn assert_reindexed_after_removing_lead(bucket_id: u64) {
    let bucket = Buckets::<Test>::get(bucket_id).unwrap();
    assert_eq!(bucket.primary_providers.to_vec(), vec![3, 4]);
    let snapshot = bucket.snapshot.expect("snapshot retained");
    // New layout: idx 0 -> old bit 1 (provider 3, unsigned) = clear;
    // idx 1 -> old bit 2 (provider 4, signed) = set => 0b0000_0010.
    assert!(
        !snapshot.primary_signers[0],
        "provider 3 (new index 0) must read as not-signed"
    );
    assert!(
        snapshot.primary_signers[1],
        "provider 4 (new index 1) must read as signed"
    );

    // And the challenge gate now resolves correctly for the new ordering:
    // provider 3 (unsigned) cannot be challenged, provider 4 (signed) can.
    assert_noop!(
        StorageProvider::challenge_checkpoint(
            RuntimeOrigin::signed(5),
            bucket_id,
            3,
            ChunkLocation {
                leaf_index: 0,
                chunk_index: 0
            }
        ),
        Error::<Test>::ProviderNotInSnapshot
    );
    assert_ok!(StorageProvider::challenge_checkpoint(
        RuntimeOrigin::signed(5),
        bucket_id,
        4,
        ChunkLocation {
            leaf_index: 0,
            chunk_index: 0,
        },
    ));
}

#[test]
fn finalize_agreement_reindexes_snapshot_bitfield() {
    use storage_primitives::EndAction;
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_three_primaries_snapshot();

        // Admin (client 1) early-terminates provider 2's primary agreement,
        // which routes through `finalize_agreement` and removes 2 (index 0).
        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            EndAction::Pay,
        ));

        assert_reindexed_after_removing_lead(bucket_id);
    });
}

/// The per-deadline challenge count is capped by `MaxChallengesPerDeadline`
/// (5 in this mock), which bounds the per-deadline index allocator. All
/// challenges created at the same clock reading share a deadline, so once the
/// cap is reached in block 1 the next `challenge_checkpoint` for that deadline
/// must be rejected with `TooManyChallengesThisBlock`.
#[test]
fn challenge_count_per_deadline_is_capped() {
    new_test_ext().execute_with(|| {
        use frame_support::traits::Get;
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);

        let cap = <Test as Config>::MaxChallengesPerDeadline::get();
        assert_eq!(cap, 5, "mock cap is sized small to keep this test cheap");

        // Fill the deadline to the cap. All land at deadline 101 (block 1 +
        // ChallengeTimeout 100) with stable indices 0..cap.
        for _ in 0..cap {
            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                bucket_id,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));
        }
        assert_eq!(Challenges::<Test>::iter_prefix(101).count(), cap as usize);
        assert_eq!(NextChallengeIndex::<Test>::get(101), cap);

        // The next challenge for the same deadline is rejected.
        assert_noop!(
            StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                bucket_id,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0
                }
            ),
            Error::<Test>::TooManyChallengesThisBlock
        );
        // The rejection left the count untouched.
        assert_eq!(NextChallengeIndex::<Test>::get(101), cap);
    });
}

// ─────────────────────────────────────────────────────────────────────────────
// cancel_challenge
// ─────────────────────────────────────────────────────────────────────────────

/// Open a checkpoint challenge from `challenger` against provider 2 on
/// `bucket_id`. The deadline is the current block + ChallengeTimeout (100):
/// 101 for a call in block 1. Every call in the same block gets the next
/// free index.
fn open_challenge(challenger: u64, bucket_id: u64) {
    assert_ok!(StorageProvider::challenge_checkpoint(
        RuntimeOrigin::signed(challenger),
        bucket_id,
        2,
        ChunkLocation {
            leaf_index: 0,
            chunk_index: 0,
        },
    ));
}

/// A challenge created one block before expiry is open for the whole
/// settlement window (`ChallengeTimeout` 100, `SettlementTimeout` 50). The
/// owner's burn does not wait for it, and the challenge still slashes the
/// provider after its deadline.
#[test]
fn owner_burns_in_settlement_window_with_an_open_challenge() {
    new_test_ext().execute_with(|| {
        let bucket_id = setup_priced_with_snapshot();
        run_to_block(100);
        open_challenge(3, bucket_id);
        let provider_free = Balances::free_balance(2);

        run_to_block(120);
        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            storage_primitives::EndAction::Burn,
        ));
        assert_eq!(held(HoldReason::AgreementPayment, 1), 0);
        assert_eq!(Balances::free_balance(2), provider_free);

        // Nothing remains for the provider to claim after the window.
        run_to_block(152);
        assert_noop!(
            StorageProvider::claim_expired_agreement(RuntimeOrigin::signed(2), bucket_id, 2),
            Error::<Test>::AgreementNotFound
        );

        assert_eq!(pending_challenges(2), 1);
        run_to_block(201);
        assert_ok!(StorageProvider::resolve_expired_challenge(
            RuntimeOrigin::signed(3),
            ChallengeId {
                deadline: 200,
                index: 0,
            },
        ));
        assert_eq!(Providers::<Test>::get(2).unwrap().stake, 0);
    });
}

#[test]
fn cancel_challenge_refunds_deposit_and_resolves_counter() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);
        let free_before = Balances::free_balance(3);

        open_challenge(3, bucket_id);
        let challenge_id = ChallengeId {
            deadline: 101,
            index: 0,
        };
        assert_eq!(held(HoldReason::ChallengeDeposit, 3), 100);
        assert_eq!(pending_challenges(2), 1);

        run_to_block(5);
        assert_ok!(StorageProvider::cancel_challenge(
            RuntimeOrigin::signed(3),
            challenge_id
        ));

        assert!(Challenges::<Test>::get(101, 0).is_none());
        assert_eq!(held(HoldReason::ChallengeDeposit, 3), 0);
        assert_eq!(Balances::free_balance(3), free_before);
        assert_eq!(pending_challenges(2), 0);

        // Cancellation does not change the provider's stats.
        let stats = Providers::<Test>::get(2).unwrap().stats;
        assert_eq!(stats.challenges_received_authorized, 0);
        assert_eq!(stats.challenges_received_public, 0);
        assert_eq!(stats.challenges_failed, 0);

        let expected_event = RuntimeEvent::StorageProvider(crate::Event::ChallengeCancelled {
            challenge_id,
            bucket_id,
            provider: 2,
            challenger: 3,
            deposit: 100,
        });
        assert!(frame_system::Pallet::<Test>::events()
            .iter()
            .any(|r| r.event == expected_event));
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn cancel_challenge_fails_not_challenger() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);
        open_challenge(3, bucket_id);
        let challenge_id = ChallengeId {
            deadline: 101,
            index: 0,
        };

        // Neither the challenged provider nor a stranger may cancel.
        assert_noop!(
            StorageProvider::cancel_challenge(RuntimeOrigin::signed(2), challenge_id),
            Error::<Test>::NotChallengeCreator
        );
        assert_noop!(
            StorageProvider::cancel_challenge(RuntimeOrigin::signed(4), challenge_id),
            Error::<Test>::NotChallengeCreator
        );
        assert!(Challenges::<Test>::get(101, 0).is_some());
    });
}

#[test]
fn cancel_challenge_fails_unknown_id() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        assert_noop!(
            StorageProvider::cancel_challenge(
                RuntimeOrigin::signed(3),
                ChallengeId {
                    deadline: 101,
                    index: 0,
                }
            ),
            Error::<Test>::ChallengeNotFound
        );
    });
}

/// An expired challenge stays open until someone resolves it, and the
/// challenger may cancel any open challenge. The cancel settles it once:
/// full refund, no slash, and `resolve_expired_challenge` finds nothing left.
#[test]
fn cancel_challenge_after_deadline_settles_without_slash() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);
        open_challenge(3, bucket_id);
        let challenge_id = ChallengeId {
            deadline: 101,
            index: 0,
        };
        let provider_stake_before = Providers::<Test>::get(2).unwrap().stake;

        frame_system::Pallet::<Test>::set_block_number(102);
        assert_ok!(StorageProvider::cancel_challenge(
            RuntimeOrigin::signed(3),
            challenge_id
        ));

        assert_eq!(held(HoldReason::ChallengeDeposit, 3), 0);
        assert_eq!(
            Providers::<Test>::get(2).unwrap().stake,
            provider_stake_before
        );
        assert_noop!(
            StorageProvider::resolve_expired_challenge(RuntimeOrigin::signed(4), challenge_id),
            Error::<Test>::ChallengeNotFound
        );
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn cancel_challenge_fails_after_response() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);
        assert_ok!(challenge_offchain_past_snapshot(3, bucket_id, 2));
        let challenge_id = ChallengeId {
            deadline: 101,
            index: 0,
        };

        // A valid `Superseded` defense needs a newer canonical root.
        run_to_block(2);
        advance_snapshot_root(bucket_id);
        assert_ok!(StorageProvider::respond_to_challenge(
            RuntimeOrigin::signed(2),
            challenge_id,
            crate::ChallengeResponse::Superseded,
        ));

        assert_noop!(
            StorageProvider::cancel_challenge(RuntimeOrigin::signed(3), challenge_id),
            Error::<Test>::ChallengeNotFound
        );
    });
}

/// Two challengers, same provider, same deadline. Cancelling one leaves the
/// other addressable, funded, and counted.
#[test]
fn cancel_challenge_leaves_sibling_untouched() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);
        open_challenge(3, bucket_id);
        open_challenge(4, bucket_id);
        assert_eq!(pending_challenges(2), 2);

        assert_ok!(StorageProvider::cancel_challenge(
            RuntimeOrigin::signed(3),
            ChallengeId {
                deadline: 101,
                index: 0,
            }
        ));

        assert!(Challenges::<Test>::get(101, 0).is_none());
        let sibling = Challenges::<Test>::get(101, 1).unwrap();
        assert_eq!(sibling.challenger, 4);
        assert_eq!(held(HoldReason::ChallengeDeposit, 3), 0);
        assert_eq!(held(HoldReason::ChallengeDeposit, 4), 100);
        assert_eq!(pending_challenges(2), 1);
        assert_ok!(StorageProvider::do_try_state());
    });
}

// ─────────────────────────────────────────────────────────────────────────────
// CheckChallengeResponse
// ─────────────────────────────────────────────────────────────────────────────

/// Validate a `respond_to_challenge` from `who` through
/// `CheckChallengeResponse`, as the transaction pool and the block builder do.
fn validate_response(
    who: u64,
    challenge_index: u16,
    response: ChallengeResponse<Test>,
) -> Result<ValidTransaction, TransactionValidityError> {
    use frame_support::dispatch::GetDispatchInfo;
    use sp_runtime::traits::DispatchTransaction;

    let call = RuntimeCall::StorageProvider(crate::Call::respond_to_challenge {
        challenge_id: ChallengeId {
            deadline: 101,
            index: challenge_index,
        },
        response,
    });
    crate::CheckChallengeResponse::<Test>::new()
        .validate_only(
            RuntimeOrigin::signed(who),
            &call,
            &call.get_dispatch_info(),
            0,
            TransactionSource::External,
            0,
        )
        .map(|(valid, _, _)| valid)
}

/// A provider that races the challenger's `cancel_challenge` and loses must
/// not pay for the response: once the cancel is in, the response fails
/// validation, so the pool and the block builder drop it instead of
/// including it and charging a fee sized by the chunk it carries.
#[test]
fn response_after_cancel_is_rejected_before_dispatch() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);
        open_challenge(3, bucket_id);
        assert_ok!(validate_response(2, 0, ChallengeResponse::Superseded));

        assert_ok!(StorageProvider::cancel_challenge(
            RuntimeOrigin::signed(3),
            ChallengeId {
                deadline: 101,
                index: 0,
            }
        ));

        assert_eq!(
            validate_response(2, 0, ChallengeResponse::Superseded),
            Err(InvalidTransaction::Stale.into())
        );
    });
}

/// A response after the deadline fails validation with `Stale`. The
/// challenge remains in storage until `resolve_expired_challenge`.
#[test]
fn response_after_the_deadline_is_rejected_before_dispatch() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);
        open_challenge(3, bucket_id);

        run_to_block(101);
        assert_ok!(validate_response(2, 0, ChallengeResponse::Superseded));

        run_to_block(102);
        assert!(Challenges::<Test>::contains_key(101, 0));
        assert_eq!(
            validate_response(2, 0, ChallengeResponse::Superseded),
            Err(InvalidTransaction::Stale.into())
        );
    });
}

/// Only the challenged provider can answer, so no other account can put a
/// response in the pool that would fail at dispatch.
#[test]
fn response_from_another_account_is_rejected_before_dispatch() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);
        open_challenge(3, bucket_id);

        for who in [3, 4] {
            assert_eq!(
                validate_response(who, 0, ChallengeResponse::Superseded),
                Err(InvalidTransaction::BadSigner.into())
            );
        }
    });
}

/// The extension declares two storage reads for a response (the anchor block
/// and the challenge) and no weight for any other call.
#[test]
fn extension_weight_is_two_reads_for_a_response() {
    use frame_support::{traits::Get, weights::Weight};
    use sp_runtime::traits::TransactionExtension;

    let extension = crate::CheckChallengeResponse::<Test>::new();
    let response = RuntimeCall::StorageProvider(crate::Call::respond_to_challenge {
        challenge_id: ChallengeId {
            deadline: 101,
            index: 0,
        },
        response: ChallengeResponse::Superseded,
    });
    let other = RuntimeCall::System(frame_system::Call::remark { remark: vec![] });

    let db_weight: frame_support::weights::RuntimeDbWeight =
        <Test as frame_system::Config>::DbWeight::get();

    assert_eq!(extension.weight(&response), db_weight.reads(2));
    assert_eq!(extension.weight(&other), Weight::zero());
}

/// Responses to the same challenge provide the same tag whatever they
/// contain, so the pool keeps one of them. Responses to different challenges
/// do not displace each other.
#[test]
fn responses_to_one_challenge_share_a_pool_tag() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_with_snapshot(2, 1);
        open_challenge(3, bucket_id);
        open_challenge(4, bucket_id);
        let deleted = ChallengeResponse::<Test>::Deleted;

        let tags = |index, response| validate_response(2, index, response).unwrap().provides;
        assert_eq!(
            tags(0, ChallengeResponse::Superseded),
            tags(0, deleted.clone())
        );
        assert_ne!(tags(0, deleted.clone()), tags(1, deleted));
    });
}

// ─────────────────────────────────────────────────────────────────────────────
// PR #125 challenge-overhaul tests.
//
// Kept in a nested module so they coexist with dev's top-level challenge tests
// above without name collisions.
// ─────────────────────────────────────────────────────────────────────────────
mod challenge_tests {
    use super::*;
    use frame_support::{dispatch::Pays, pallet_prelude::DispatchResult, BoundedVec};
    use sp_core::H256;
    use storage_primitives::{
        hash_children, hash_leaf, mmr, ChunkLocation, Commitment, EndAction, MmrLeaf, MmrProof,
    };

    // ─────────────────────────────────────────────────────────────────────────
    // Helpers
    // ─────────────────────────────────────────────────────────────────────────

    /// Build a valid (MMR root, MMR proof, chunk merkle proof) for a single-leaf
    /// MMR containing a single chunk. With one chunk, the data_root collapses to
    /// the chunk hash and the MMR root collapses to the leaf hash.
    fn single_chunk_proof(chunk_data: &[u8]) -> (H256, MmrProof, Vec<H256>) {
        // Single chunk → data_root is the chunk hash (no intermediate nodes).
        let (mmr_root, mmr_proof) = single_leaf_mmr(hash_leaf(chunk_data), chunk_data.len() as u64);
        let chunk_proof = vec![];
        (mmr_root, mmr_proof, chunk_proof)
    }

    /// A four-chunk file (chunk `i` is the single byte `i`, and `data_size`
    /// gives four chunks) in a single-leaf MMR. Returns the MMR root, the MMR
    /// proof, the chunk leaf hashes and the right subtree hash, which is chunk
    /// 0's second sibling.
    fn four_chunk_file() -> (H256, MmrProof, Vec<H256>, H256) {
        let size = 4 * storage_primitives::DEFAULT_CHUNK_SIZE as u64;
        let leaves: Vec<H256> = (0u8..4).map(|i| hash_leaf(&[i])).collect();
        let left = hash_children(leaves[0], leaves[1]);
        let right = hash_children(leaves[2], leaves[3]);
        let (mmr_root, mmr_proof) = single_leaf_mmr(hash_children(left, right), size);
        (mmr_root, mmr_proof, leaves, right)
    }

    /// Root and proof of a single-leaf MMR over `data_root` and `data_size`.
    fn single_leaf_mmr(data_root: H256, data_size: u64) -> (H256, MmrProof) {
        single_leaf_mmr_of_version(storage_primitives::LEAF_VERSION, data_root, data_size)
    }

    /// [`single_leaf_mmr`] with a leaf of `leaf_version`.
    fn single_leaf_mmr_of_version(
        leaf_version: u8,
        data_root: H256,
        data_size: u64,
    ) -> (H256, MmrProof) {
        let leaf = MmrLeaf {
            leaf_version,
            data_root,
            data_size,
        };
        mmr::proof(&[leaf], 0).unwrap().unwrap()
    }

    fn make_chunk_bv(data: &[u8]) -> BoundedVec<u8, <Test as Config>::MaxChunkSize> {
        data.to_vec()
            .try_into()
            .expect("chunk fits in MaxChunkSize")
    }

    /// Register provider 2, create bucket 0 owned by 1 with a primary
    /// agreement, then write a snapshot for `(mmr_root, start_seq, leaf_count)`
    /// signed by provider 2. Returns nothing — state is in storage.
    fn setup_primary_with_snapshot(mmr_root: H256, start_seq: u64, leaf_count: u64) {
        // Provider 2 stakes 200; min stake is 100. The merged pallet creates
        // the bucket together with its primary agreement when redeeming
        // provider-signed terms (`setup_agreement`), rather than the old
        // request/accept extrinsic pair.
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 100, 100);
        debug_assert_eq!(bucket_id, 0);

        // Inject a snapshot directly. Provider 2 is at index 0 in the primaries
        // BoundedVec (only provider in bucket), so bit 0 is set.
        let snapshot = BucketSnapshot {
            commitment: Commitment {
                mmr_root,
                start_seq,
                leaf_count,
            },
            checkpoint_block: System::block_number(),
            primary_signers: bitvec::bitvec![u8, Lsb0; 1],
        };
        Buckets::<Test>::mutate(0u64, |bucket| {
            let bucket = bucket.as_mut().expect("bucket exists");
            bucket.snapshot = Some(snapshot);
        });
    }

    /// Open an off-chain challenge by account 3 against provider 2 on bucket
    /// 0: leaf `leaf_index` of `commitment`, which provider 2 signed.
    fn open_offchain_challenge(commitment: Commitment, leaf_index: u64) -> ChallengeId<u64> {
        assert_ok!(StorageProvider::challenge_offchain(
            RuntimeOrigin::signed(3),
            0,
            2,
            agreement_id_of(2, 0),
            commitment,
            ChunkLocation {
                leaf_index,
                chunk_index: 0,
            },
            sign_commitment_by(2, 0, commitment),
        ));
        ChallengeId {
            deadline: 101,
            index: 0,
        }
    }

    /// Replace the snapshot of bucket 0 with `commitment`, signed by its
    /// primary.
    fn set_snapshot(commitment: Commitment) {
        Buckets::<Test>::mutate(0u64, |bucket| {
            bucket.as_mut().unwrap().snapshot = Some(BucketSnapshot {
                commitment,
                checkpoint_block: 1,
                primary_signers: bitvec::bitvec![u8, Lsb0; 1],
            });
        });
    }

    /// A commitment over seq 0..2 that no checkpoint made canonical.
    const OFFCHAIN_FORK: Commitment = Commitment {
        mmr_root: H256::repeat_byte(0xEE),
        start_seq: 0,
        leaf_count: 2,
    };

    /// The challenge at `(101, 0)` against provider 2 is still pending and
    /// nothing was slashed.
    fn assert_challenge_still_open() {
        assert!(Challenges::<Test>::get(101, 0).is_some());
        let provider = Providers::<Test>::get(2).unwrap();
        assert_eq!(provider.stake, 200);
        assert_eq!(provider.stats.challenges_failed, 0);
    }

    // ─────────────────────────────────────────────────────────────────────────
    // challenge_checkpoint — challenge creation
    // ─────────────────────────────────────────────────────────────────────────

    #[test]
    fn challenge_checkpoint_creates_challenge_in_storage() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (mmr_root, _, _) = single_chunk_proof(b"chunk-0");
            setup_primary_with_snapshot(mmr_root, 0, 1);

            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));

            // Challenge stored at deadline = block(1) + ChallengeTimeout(100) = 101, index 0.
            assert_eq!(Challenges::<Test>::iter_prefix(101).count(), 1);
            let challenge = Challenges::<Test>::get(101, 0).expect("challenge present");
            assert_eq!(challenge.provider, 2);
            assert_eq!(challenge.challenger, 3);
            assert_eq!(challenge.commitment.mmr_root, mmr_root);
            // Currently a fixed `100u32`; commit 4 will change this.
            assert_eq!(challenge.deposit, 100);
            // Challenger 3 is a stranger (not a member, owns no agreement).
            assert!(!challenge.authorized);

            // Received counters move at resolution, never at creation.
            let provider = Providers::<Test>::get(2).unwrap();
            assert_eq!(provider.stats.challenges_received_authorized, 0);
            assert_eq!(provider.stats.challenges_received_public, 0);
        });
    }

    #[test]
    fn challenge_checkpoint_fails_without_snapshot() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            register_provider(2, 200);
            // Bucket 0 with provider 2 as primary, but no snapshot written.
            let bucket_id = setup_agreement(2, 1, 100, 100);

            assert_noop!(
                StorageProvider::challenge_checkpoint(
                    RuntimeOrigin::signed(3),
                    bucket_id,
                    2,
                    ChunkLocation {
                        leaf_index: 0,
                        chunk_index: 0
                    }
                ),
                Error::<Test>::NoSnapshot
            );
        });
    }

    #[test]
    fn challenge_checkpoint_fails_if_provider_not_in_primaries() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (mmr_root, _, _) = single_chunk_proof(b"chunk-0");
            setup_primary_with_snapshot(mmr_root, 0, 1);

            // Provider 5 is not registered / not in the bucket.
            assert_noop!(
                StorageProvider::challenge_checkpoint(
                    RuntimeOrigin::signed(3),
                    0,
                    5,
                    ChunkLocation {
                        leaf_index: 0,
                        chunk_index: 0
                    }
                ),
                Error::<Test>::ProviderNotInSnapshot
            );
        });
    }

    // ─────────────────────────────────────────────────────────────────────────
    // respond_to_challenge — happy paths and rejections
    // ─────────────────────────────────────────────────────────────────────────

    #[test]
    fn respond_with_valid_proof_defends_challenge() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let chunk_data = b"chunk-0".to_vec();
            let (mmr_root, mmr_proof, chunk_proof) = single_chunk_proof(&chunk_data);
            setup_primary_with_snapshot(mmr_root, 0, 1);

            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));
            let challenge_id = ChallengeId {
                deadline: 101u64,
                index: 0u16,
            };

            assert_ok!(StorageProvider::respond_to_challenge(
                RuntimeOrigin::signed(2),
                challenge_id,
                ChallengeResponse::Proof {
                    chunk_data: make_chunk_bv(&chunk_data),
                    mmr_proof,
                    chunk_proof,
                },
            ));

            // Challenge cleared from storage.
            assert!(Challenges::<Test>::get(101, 0).is_none());
            // A valid defense never touches stake. Challenger 3 is a public
            // stranger, so the whole deposit reimburses the provider and the
            // defense is counted under the public tier.
            let provider = Providers::<Test>::get(2).unwrap();
            assert_eq!(provider.stake, 200);
            assert_eq!(provider.stats.challenges_failed, 0);
            assert_eq!(provider.stats.challenges_received_public, 1);
            assert_eq!(provider.stats.challenges_received_authorized, 0);
        });
    }

    /// A leaf whose `leaf_version` the pallet does not know has an undefined
    /// chunk size and tree shape, so no proof for it verifies.
    #[test]
    fn unknown_leaf_version_is_an_invalid_proof() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let chunk_data = b"chunk-0".to_vec();
            let (mmr_root, mmr_proof) = single_leaf_mmr_of_version(
                storage_primitives::LEAF_VERSION + 1,
                hash_leaf(&chunk_data),
                chunk_data.len() as u64,
            );
            setup_primary_with_snapshot(mmr_root, 0, 1);

            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));
            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    ChallengeId {
                        deadline: 101u64,
                        index: 0u16,
                    },
                    ChallengeResponse::Proof {
                        chunk_data: make_chunk_bv(&chunk_data),
                        mmr_proof,
                        chunk_proof: vec![],
                    },
                ),
                Error::<Test>::InvalidProof
            );
            assert_challenge_still_open();
        });
    }

    /// A `ChunkOutOfRange` response for a leaf with an unknown `leaf_version`
    /// is rejected: the pallet cannot count that leaf's chunks.
    #[test]
    fn unknown_leaf_version_rejects_chunk_out_of_range() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (mmr_root, mmr_proof) = single_leaf_mmr_of_version(
                storage_primitives::LEAF_VERSION + 1,
                hash_leaf(b"chunk-0"),
                7,
            );
            setup_primary_with_snapshot(mmr_root, 0, 1);

            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 1,
                },
            ));
            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    ChallengeId {
                        deadline: 101u64,
                        index: 0u16,
                    },
                    ChallengeResponse::ChunkOutOfRange { mmr_proof },
                ),
                Error::<Test>::InvalidProof
            );
            assert_challenge_still_open();
        });
    }

    #[test]
    fn respond_to_nonexistent_challenge_fails() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (_, mmr_proof, chunk_proof) = single_chunk_proof(b"chunk-0");
            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    ChallengeId {
                        deadline: 999u64,
                        index: 0u16,
                    },
                    ChallengeResponse::Proof {
                        chunk_data: make_chunk_bv(b"chunk-0"),
                        mmr_proof,
                        chunk_proof,
                    },
                ),
                Error::<Test>::ChallengeNotFound
            );
        });
    }

    #[test]
    fn respond_with_wrong_provider_fails() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let chunk_data = b"chunk-0".to_vec();
            let (mmr_root, mmr_proof, chunk_proof) = single_chunk_proof(&chunk_data);
            setup_primary_with_snapshot(mmr_root, 0, 1);
            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));

            // Account 4 is not the challenged provider.
            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(4),
                    ChallengeId {
                        deadline: 101u64,
                        index: 0u16,
                    },
                    ChallengeResponse::Proof {
                        chunk_data: make_chunk_bv(&chunk_data),
                        mmr_proof,
                        chunk_proof,
                    },
                ),
                Error::<Test>::NotChallengeProvider
            );
        });
    }

    #[test]
    fn respond_with_valid_proof_in_multi_chunk_file_defends_challenge() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (mmr_root, mmr_proof, leaves, right) = four_chunk_file();
            setup_primary_with_snapshot(mmr_root, 0, 1);
            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));

            assert_ok!(StorageProvider::respond_to_challenge(
                RuntimeOrigin::signed(2),
                ChallengeId {
                    deadline: 101u64,
                    index: 0u16,
                },
                ChallengeResponse::Proof {
                    chunk_data: make_chunk_bv(&[0u8]),
                    mmr_proof,
                    chunk_proof: vec![leaves[1], right],
                },
            ));

            assert!(Challenges::<Test>::get(101, 0).is_none());
            assert_eq!(Providers::<Test>::get(2).unwrap().stake, 200);
        });
    }

    /// The bytes of an internal node must not defend a chunk challenge: a
    /// provider holding only the node `H(l0, l1)` cannot answer for chunk 0
    /// with that node's bytes and one sibling.
    #[test]
    fn respond_with_internal_node_bytes_as_chunk_is_rejected() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (mmr_root, mmr_proof, leaves, right) = four_chunk_file();
            setup_primary_with_snapshot(mmr_root, 0, 1);
            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));

            let mut node_bytes = leaves[0].as_bytes().to_vec();
            node_bytes.extend_from_slice(leaves[1].as_bytes());
            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    ChallengeId {
                        deadline: 101u64,
                        index: 0u16,
                    },
                    ChallengeResponse::Proof {
                        chunk_data: make_chunk_bv(&node_bytes),
                        mmr_proof,
                        chunk_proof: vec![right],
                    },
                ),
                Error::<Test>::InvalidProof
            );
            assert_challenge_still_open();
        });
    }

    /// A response whose chunk-Merkle proof does not verify is rejected and
    /// slashes nothing: a bad answer must not cost the provider its stake,
    /// and the challenge stays open for a correct one.
    #[test]
    fn respond_with_invalid_chunk_proof_is_rejected() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let chunk_data = b"chunk-0".to_vec();
            let (mmr_root, mmr_proof, _good_proof) = single_chunk_proof(&chunk_data);
            setup_primary_with_snapshot(mmr_root, 0, 1);
            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));

            // Bogus chunk proof — extra sibling won't recombine to the data root.
            let bad_chunk_proof = vec![H256::repeat_byte(0xab)];
            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    ChallengeId {
                        deadline: 101u64,
                        index: 0u16,
                    },
                    ChallengeResponse::Proof {
                        chunk_data: make_chunk_bv(&chunk_data),
                        mmr_proof,
                        chunk_proof: bad_chunk_proof,
                    },
                ),
                Error::<Test>::InvalidProof
            );
            assert_challenge_still_open();
        });
    }

    /// Proof data for a 3-chunk leaf (`data_size = 2 * DEFAULT_CHUNK_SIZE + 10`)
    /// with chunk tree `H(H(c0, c1), c2)`. Returns the MMR root, the MMR proof,
    /// the last chunk and its Merkle proof.
    fn three_chunk_proof() -> (H256, MmrProof, Vec<u8>, Vec<H256>) {
        let size = storage_primitives::DEFAULT_CHUNK_SIZE as u64;
        let c0 = storage_primitives::hash_leaf(b"chunk-0");
        let c1 = storage_primitives::hash_leaf(b"chunk-1");
        let last_chunk = b"0123456789".to_vec();
        let c2 = storage_primitives::hash_leaf(&last_chunk);
        let left = storage_primitives::hash_children(c0, c1);
        let data_root = storage_primitives::hash_children(left, c2);
        let (mmr_root, mmr_proof) = single_leaf_mmr(data_root, 2 * size + 10);
        let chunk_proof = vec![left];
        (mmr_root, mmr_proof, last_chunk, chunk_proof)
    }

    /// Open a challenge on `chunk_index` of leaf 0 and answer it with the last
    /// chunk of `three_chunk_proof`.
    fn respond_with_last_chunk(chunk_index: u64) -> DispatchResult {
        let (mmr_root, mmr_proof, chunk_data, chunk_proof) = three_chunk_proof();
        setup_primary_with_snapshot(mmr_root, 0, 1);
        assert_ok!(StorageProvider::challenge_checkpoint(
            RuntimeOrigin::signed(3),
            0,
            2,
            ChunkLocation {
                leaf_index: 0,
                chunk_index,
            },
        ));
        StorageProvider::respond_to_challenge(
            RuntimeOrigin::signed(2),
            ChallengeId {
                deadline: 101u64,
                index: 0u16,
            },
            ChallengeResponse::Proof {
                chunk_data: make_chunk_bv(&chunk_data),
                mmr_proof,
                chunk_proof,
            },
        )
    }

    /// The verifier derives the chunk count from the leaf's `data_size`.
    #[test]
    fn respond_with_valid_proof_for_last_of_three_chunks_defends_challenge() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            assert_ok!(respond_with_last_chunk(2));
            assert!(Challenges::<Test>::get(101, 0).is_none());
        });
    }

    /// The proof recombines to the data root for a two-leaf tree; only the
    /// chunk count from `data_size` rejects it.
    #[test]
    fn respond_with_last_chunk_for_wrong_index_is_rejected() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            assert_err!(respond_with_last_chunk(1), Error::<Test>::InvalidProof);
            assert_challenge_still_open();
        });
    }

    #[test]
    fn respond_with_chunk_index_beyond_chunk_count_is_rejected() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            assert_err!(respond_with_last_chunk(3), Error::<Test>::InvalidProof);
            assert_challenge_still_open();
        });
    }

    /// An MMR proof that does not bag to the challenged root is rejected.
    #[test]
    fn respond_with_invalid_mmr_proof_is_rejected() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let chunk_data = b"chunk-0".to_vec();
            let (mmr_root, _, chunk_proof) = single_chunk_proof(&chunk_data);
            setup_primary_with_snapshot(mmr_root, 0, 1);
            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));

            // An MMR proof for a different leaf — its bagged root won't match
            // the challenged root.
            let bad_leaf = MmrLeaf {
                leaf_version: storage_primitives::LEAF_VERSION,
                data_root: H256::repeat_byte(0xff),
                data_size: 1,
            };
            let bad_mmr_proof = MmrProof {
                leaf: bad_leaf,
                items: vec![],
            };
            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    ChallengeId {
                        deadline: 101u64,
                        index: 0u16,
                    },
                    ChallengeResponse::Proof {
                        chunk_data: make_chunk_bv(&chunk_data),
                        mmr_proof: bad_mmr_proof,
                        chunk_proof,
                    },
                ),
                Error::<Test>::InvalidProof
            );
            assert_challenge_still_open();
        });
    }

    /// `Superseded` claimed against a leaf the snapshot does not cover is
    /// rejected: the data may still be live, so the provider has to prove it.
    /// `challenge_checkpoint` can no longer reach such a leaf (its target is
    /// bound by the snapshot's `leaf_count`), so the challenge comes in through
    /// a provider-signed off-chain commitment claiming more leaves.
    #[test]
    fn respond_with_bogus_superseded_claim_is_rejected() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            register_provider(2, 200);
            let bucket_id = setup_agreement(2, 1, 50, 200);

            // Current snapshot covers seq 0..1.
            let (snap_root, _, _) = single_chunk_proof(b"chunk-0");
            Buckets::<Test>::mutate(bucket_id, |bucket| {
                let bucket = bucket.as_mut().unwrap();
                bucket.snapshot = Some(BucketSnapshot {
                    commitment: Commitment {
                        mmr_root: snap_root,
                        start_seq: 0,
                        leaf_count: 1,
                    },
                    checkpoint_block: 1,
                    primary_signers: bitvec::bitvec![u8, Lsb0; 1],
                });
            });

            // Signed commitment with leaf_count 6, target leaf 5: the leaf
            // exists for the creation guard but seq 5 is outside the canonical
            // range 0..1.
            let root = H256::repeat_byte(0xEE);
            let sig = signed_offchain_commitment(2, bucket_id, root, 0, 6);
            assert_ok!(StorageProvider::challenge_offchain(
                RuntimeOrigin::signed(3),
                bucket_id,
                2,
                agreement_id_of(2, bucket_id),
                Commitment {
                    mmr_root: root,
                    start_seq: 0,
                    leaf_count: 6,
                },
                ChunkLocation {
                    leaf_index: 5,
                    chunk_index: 0,
                },
                sig,
            ));
            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    ChallengeId {
                        deadline: 101u64,
                        index: 0u16,
                    },
                    ChallengeResponse::Superseded,
                ),
                Error::<Test>::InvalidSupersededClaim
            );
            assert_challenge_still_open();
        });
    }

    /// Without a canonical snapshot there is nothing a `Superseded` claim can
    /// point at, so it is rejected and the challenge stays open.
    #[test]
    fn superseded_is_rejected_without_snapshot() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            register_provider(2, 200);
            assert_eq!(setup_agreement(2, 1, 100, 100), 0);
            let id = open_offchain_challenge(OFFCHAIN_FORK, 1);
            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    id,
                    ChallengeResponse::Superseded,
                ),
                Error::<Test>::InvalidSupersededClaim
            );
            assert_challenge_still_open();
        });
    }

    /// A rejected response is not final: the provider can still answer
    /// correctly before the deadline and defend the challenge.
    #[test]
    fn invalid_response_can_be_corrected_before_deadline() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let chunk_data = b"chunk-0".to_vec();
            let (mmr_root, mmr_proof, chunk_proof) = single_chunk_proof(&chunk_data);
            setup_primary_with_snapshot(mmr_root, 0, 1);
            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));

            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    ChallengeId {
                        deadline: 101u64,
                        index: 0u16,
                    },
                    ChallengeResponse::Superseded,
                ),
                Error::<Test>::InvalidSupersededClaim
            );
            assert_ok!(StorageProvider::respond_to_challenge(
                RuntimeOrigin::signed(2),
                ChallengeId {
                    deadline: 101u64,
                    index: 0u16,
                },
                ChallengeResponse::Proof {
                    chunk_data: make_chunk_bv(&chunk_data),
                    mmr_proof,
                    chunk_proof,
                },
            ));
            assert!(Challenges::<Test>::get(101, 0).is_none());
            assert_eq!(Providers::<Test>::get(2).unwrap().stake, 200);
        });
    }

    /// Respond to the challenge at `(101, 0)` as provider 2.
    fn respond_as_provider(response: ChallengeResponse<Test>) -> DispatchResult {
        StorageProvider::respond_to_challenge(
            RuntimeOrigin::signed(2),
            ChallengeId {
                deadline: 101u64,
                index: 0u16,
            },
            response,
        )
    }

    /// `Deleted` needs the snapshot's `start_seq` past the challenged leaf.
    /// A provider that lost the data cannot claim a deletion that no
    /// checkpoint made: the response is rejected, the challenge stays open and
    /// the provider is slashed at expiry.
    #[test]
    fn deleted_claim_is_rejected() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (mmr_root, _, _) = single_chunk_proof(b"chunk-0");
            setup_primary_with_snapshot(mmr_root, 0, 1);
            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));

            // The snapshot starts at 0, so no deletion covers seq 0.
            assert_noop!(
                respond_as_provider(ChallengeResponse::Deleted),
                Error::<Test>::InvalidDeletionClaim
            );
            assert_challenge_still_open();

            System::set_block_number(102);
            assert_ok!(StorageProvider::resolve_expired_challenge(
                RuntimeOrigin::signed(3),
                ChallengeId {
                    deadline: 101u64,
                    index: 0u16,
                },
            ));
            assert_eq!(Providers::<Test>::get(2).unwrap().stake, 0);
        });
    }

    /// A bucket without a snapshot has no deletion either.
    #[test]
    fn deleted_claim_is_rejected_without_a_snapshot() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (mmr_root, _, _) = single_chunk_proof(b"chunk-0");
            setup_primary_with_snapshot(mmr_root, 0, 1);
            let id = open_offchain_challenge(OFFCHAIN_FORK, 1);
            Buckets::<Test>::mutate(0u64, |bucket| bucket.as_mut().unwrap().snapshot = None);

            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    id,
                    ChallengeResponse::Deleted,
                ),
                Error::<Test>::InvalidDeletionClaim
            );
            assert_challenge_still_open();
        });
    }

    /// An off-chain challenge on a leaf at or past the snapshot's `start_seq`
    /// cannot be answered with `Deleted`, even when the snapshot starts later
    /// than 0.
    #[test]
    fn deleted_claim_is_rejected_for_an_offchain_leaf_past_the_snapshot_start() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (mmr_root, _, _) = single_chunk_proof(b"chunk-0");
            setup_primary_with_snapshot(mmr_root, 0, 1);
            // The challenged seq is 5.
            let offchain = Commitment {
                mmr_root: H256::repeat_byte(0xEE),
                start_seq: 0,
                leaf_count: 10,
            };
            let id = open_offchain_challenge(offchain, 5);
            // A deletion of seq 0..5 stops at the challenged leaf.
            set_snapshot(Commitment {
                mmr_root,
                start_seq: 5,
                leaf_count: 1,
            });

            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    id,
                    ChallengeResponse::Deleted,
                ),
                Error::<Test>::InvalidDeletionClaim
            );
            assert_challenge_still_open();
        });
    }

    /// After the admin's deletion checkpoint, `Deleted` answers a challenge on
    /// a deleted leaf and the provider keeps its stake.
    #[test]
    fn deleted_is_accepted_after_the_admins_deletion_checkpoint() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (mmr_root, _, _) = single_chunk_proof(b"chunk-0");
            setup_primary_with_snapshot(mmr_root, 0, 1);
            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));
            let deletion = Commitment {
                mmr_root: H256::zero(),
                start_seq: 1,
                leaf_count: 0,
            };
            assert_ok!(StorageProvider::checkpoint(
                RuntimeOrigin::signed(1),
                0,
                deletion,
                sign_commitment(0, deletion, &[2]),
            ));

            assert_ok!(respond_as_provider(ChallengeResponse::Deleted));
            assert!(Challenges::<Test>::get(101, 0).is_none());
            assert_eq!(Providers::<Test>::get(2).unwrap().stake, 200);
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

    /// `Deleted` encodes as the single byte 0x02: its index stays between
    /// `ChunkOutOfRange` and `Superseded`.
    #[test]
    fn deleted_encodes_as_one_byte() {
        use codec::Encode;
        assert_eq!(ChallengeResponse::<Test>::Deleted.encode(), vec![2u8]);
        assert_eq!(ChallengeResponse::<Test>::Superseded.encode(), vec![3u8]);
    }

    /// A later checkpoint does not answer a checkpoint challenge. The
    /// challenged commitment was the snapshot, the new snapshot still covers
    /// the leaf, and the provider must still store it: only `Proof` answers.
    #[test]
    fn superseded_is_rejected_for_a_checkpoint_challenge() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let chunk_data = b"chunk-0".to_vec();
            let (mmr_root, _, _) = single_chunk_proof(&chunk_data);
            setup_primary_with_snapshot(mmr_root, 0, 1);
            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));
            assert_eq!(
                Challenges::<Test>::get(101, 0).unwrap().kind,
                ChallengeKind::Checkpoint
            );

            // A later checkpoint with another root covers seq 0..10.
            Buckets::<Test>::mutate(0u64, |bucket| {
                let bucket = bucket.as_mut().unwrap();
                bucket.snapshot = Some(BucketSnapshot {
                    commitment: Commitment {
                        mmr_root: H256::repeat_byte(0x77),
                        start_seq: 0,
                        leaf_count: 10,
                    },
                    checkpoint_block: 1,
                    primary_signers: bitvec::bitvec![u8, Lsb0; 1],
                });
            });

            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    ChallengeId {
                        deadline: 101u64,
                        index: 0u16,
                    },
                    ChallengeResponse::Superseded,
                ),
                Error::<Test>::InvalidSupersededClaim
            );
            assert_challenge_still_open();
        });
    }

    /// `challenge_offchain` accepts a leaf at the snapshot's end and rejects
    /// the last leaf that the snapshot covers.
    #[test]
    fn challenge_offchain_rejects_a_leaf_the_snapshot_covers() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (snap_root, _, _) = single_chunk_proof(b"chunk-0");
            // The snapshot covers seq 0..3.
            setup_primary_with_snapshot(snap_root, 0, 3);

            // The signed commitment covers seq 2..4: its leaf 0 is seq 2.
            let commitment = Commitment {
                mmr_root: H256::repeat_byte(0xEE),
                start_seq: 2,
                leaf_count: 2,
            };
            let challenge = |leaf_index| {
                StorageProvider::challenge_offchain(
                    RuntimeOrigin::signed(3),
                    0,
                    2,
                    agreement_id_of(2, 0),
                    commitment,
                    ChunkLocation {
                        leaf_index,
                        chunk_index: 0,
                    },
                    sign_commitment_by(2, 0, commitment),
                )
            };

            assert_noop!(challenge(0), Error::<Test>::LeafInSnapshot);
            assert_ok!(challenge(1));
            assert_eq!(
                Challenges::<Test>::get(101, 0).unwrap().kind,
                ChallengeKind::Offchain
            );
        });
    }

    /// `challenge_offchain` rejects a leaf below the snapshot's `start_seq`:
    /// a deletion removed it.
    #[test]
    fn challenge_offchain_rejects_a_deleted_leaf() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (snap_root, _, _) = single_chunk_proof(b"chunk-0");
            // The snapshot covers seq 5..8.
            setup_primary_with_snapshot(snap_root, 5, 3);

            // The signed commitment covers seq 3..10: its leaf 0 is seq 3.
            let commitment = Commitment {
                mmr_root: H256::repeat_byte(0xEE),
                start_seq: 3,
                leaf_count: 7,
            };
            let challenge = |leaf_index| {
                StorageProvider::challenge_offchain(
                    RuntimeOrigin::signed(3),
                    0,
                    2,
                    agreement_id_of(2, 0),
                    commitment,
                    ChunkLocation {
                        leaf_index,
                        chunk_index: 0,
                    },
                    sign_commitment_by(2, 0, commitment),
                )
            };

            assert_noop!(challenge(1), Error::<Test>::ChallengedLeafDeleted);
            assert_noop!(challenge(2), Error::<Test>::LeafInSnapshot);
            assert_ok!(challenge(5));
        });
    }

    /// A `Superseded` claim on a commitment that a checkpoint made the snapshot
    /// is rejected: the challenged root equals the snapshot's root, the data
    /// is live, and the provider must answer with a `Proof`.
    #[test]
    fn superseded_is_rejected_when_root_matches_canonical() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (snap_root, _, _) = single_chunk_proof(b"chunk-0");
            // The snapshot covers seq 0..1, so seq 1 is past its end.
            setup_primary_with_snapshot(snap_root, 0, 1);
            let id = open_offchain_challenge(OFFCHAIN_FORK, 1);

            // A checkpoint makes the challenged commitment the snapshot.
            set_snapshot(OFFCHAIN_FORK);

            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    id,
                    ChallengeResponse::Superseded,
                ),
                Error::<Test>::InvalidSupersededClaim
            );
            assert_challenge_still_open();
        });
    }

    /// A leaf below the snapshot's `start_seq` was deleted. The response for
    /// it is `Deleted`, not `Superseded`, also when the
    /// snapshot's root differs from the challenged one.
    #[test]
    fn superseded_is_rejected_when_seq_below_canonical_start() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (snap_root, _, _) = single_chunk_proof(b"chunk-0");
            // The snapshot covers seq 0..1, so seq 1 is past its end.
            setup_primary_with_snapshot(snap_root, 0, 1);
            let id = open_offchain_challenge(OFFCHAIN_FORK, 1);

            // A deletion moves the snapshot to seq 5..15 with another root.
            set_snapshot(Commitment {
                mmr_root: H256::repeat_byte(0x77),
                start_seq: 5,
                leaf_count: 10,
            });

            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    id,
                    ChallengeResponse::Superseded,
                ),
                Error::<Test>::InvalidSupersededClaim
            );
            assert_challenge_still_open();
        });
    }

    #[test]
    fn respond_after_deadline_fails() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let chunk_data = b"chunk-0".to_vec();
            let (mmr_root, mmr_proof, chunk_proof) = single_chunk_proof(&chunk_data);
            setup_primary_with_snapshot(mmr_root, 0, 1);
            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));

            // One block past the deadline: the response is rejected.
            System::set_block_number(102);
            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    ChallengeId {
                        deadline: 101u64,
                        index: 0u16,
                    },
                    ChallengeResponse::Proof {
                        chunk_data: make_chunk_bv(&chunk_data),
                        mmr_proof,
                        chunk_proof,
                    },
                ),
                Error::<Test>::ChallengeExpired
            );
        });
    }

    // ─────────────────────────────────────────────────────────────────────────
    // resolve_expired_challenge — lazy timeout slashing
    // ─────────────────────────────────────────────────────────────────────────

    /// Challenge from account 3 against provider 2 at block 1: deadline 101,
    /// index 0.
    fn open_challenge() -> ChallengeId<u64> {
        System::set_block_number(1);
        let (mmr_root, _, _) = single_chunk_proof(b"chunk-0");
        setup_primary_with_snapshot(mmr_root, 0, 1);
        assert_ok!(StorageProvider::challenge_checkpoint(
            RuntimeOrigin::signed(3),
            0,
            2,
            ChunkLocation {
                leaf_index: 0,
                chunk_index: 0,
            },
        ));
        ChallengeId {
            deadline: 101,
            index: 0,
        }
    }

    /// Anyone may resolve an expired challenge; the call is free, the whole
    /// stake moves to the Treasury, the challenger gets the deposit back and
    /// the provider's pending counter drops so its exits unblock.
    #[test]
    fn resolve_expired_challenge_slashes_refunds_and_clears() {
        new_test_ext().execute_with(|| {
            let id = open_challenge();
            let stake = Providers::<Test>::get(2).unwrap().stake;
            let treasury_before = Balances::free_balance(999);
            let issuance_before = Balances::total_issuance();
            assert_eq!(held(HoldReason::ChallengeDeposit, 3), 100);

            System::set_block_number(102);
            let post =
                StorageProvider::resolve_expired_challenge(RuntimeOrigin::signed(5), id).unwrap();
            assert_eq!(post.pays_fee, Pays::No);

            let provider = Providers::<Test>::get(2).unwrap();
            assert_eq!(provider.stake, 0);
            assert_eq!(provider.stats.challenges_failed, 1);
            assert_eq!(Balances::free_balance(999), treasury_before + stake);
            // The slash does not end the agreement.
            assert!(StorageAgreements::<Test>::get(0, 2).is_some());
            assert_eq!(Balances::total_issuance(), issuance_before);
            assert_eq!(held(HoldReason::ChallengeDeposit, 3), 0);
            assert_eq!(pending_challenges(2), 0);
            assert!(Challenges::<Test>::get(101, 0).is_none());
            assert_eq!(NextChallengeIndex::<Test>::get(101), 0);
            let expected = RuntimeEvent::StorageProvider(crate::Event::ChallengeSlashed {
                challenge_id: id,
                provider: 2,
                slashed_amount: stake,
            });
            assert!(System::events().iter().any(|r| r.event == expected));
        });
    }

    /// Until the deadline passes the provider may still respond, so resolving
    /// is rejected — including at the deadline block itself.
    #[test]
    fn resolve_expired_challenge_fails_before_deadline() {
        new_test_ext().execute_with(|| {
            let id = open_challenge();
            for anchor in [100u64, 101] {
                System::set_block_number(anchor);
                assert_noop!(
                    StorageProvider::resolve_expired_challenge(RuntimeOrigin::signed(5), id),
                    Error::<Test>::ChallengeNotExpired
                );
            }
        });
    }

    /// A challenge resolves once; the second attempt pays a fee and fails.
    #[test]
    fn resolve_expired_challenge_fails_twice() {
        new_test_ext().execute_with(|| {
            let id = open_challenge();
            System::set_block_number(102);
            assert_ok!(StorageProvider::resolve_expired_challenge(
                RuntimeOrigin::signed(5),
                id
            ));
            assert_noop!(
                StorageProvider::resolve_expired_challenge(RuntimeOrigin::signed(5), id),
                Error::<Test>::ChallengeNotFound
            );
        });
    }

    /// Respond and resolve are mutually exclusive: whichever consumes the
    /// challenge first leaves `ChallengeNotFound` for the other.
    #[test]
    fn respond_then_resolve_fails() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let chunk_data = b"chunk-0".to_vec();
            let (mmr_root, mmr_proof, chunk_proof) = single_chunk_proof(&chunk_data);
            setup_primary_with_snapshot(mmr_root, 0, 1);
            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));
            let id = ChallengeId {
                deadline: 101u64,
                index: 0u16,
            };

            System::set_block_number(101);
            assert_ok!(StorageProvider::respond_to_challenge(
                RuntimeOrigin::signed(2),
                id,
                ChallengeResponse::Proof {
                    chunk_data: make_chunk_bv(&chunk_data),
                    mmr_proof,
                    chunk_proof,
                },
            ));
            System::set_block_number(102);
            assert_noop!(
                StorageProvider::resolve_expired_challenge(RuntimeOrigin::signed(5), id),
                Error::<Test>::ChallengeNotFound
            );
        });
    }

    #[test]
    fn resolve_then_respond_fails() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let chunk_data = b"chunk-0".to_vec();
            let (mmr_root, mmr_proof, chunk_proof) = single_chunk_proof(&chunk_data);
            setup_primary_with_snapshot(mmr_root, 0, 1);
            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));
            let id = ChallengeId {
                deadline: 101u64,
                index: 0u16,
            };

            System::set_block_number(102);
            assert_ok!(StorageProvider::resolve_expired_challenge(
                RuntimeOrigin::signed(5),
                id
            ));
            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    id,
                    ChallengeResponse::Proof {
                        chunk_data: make_chunk_bv(&chunk_data),
                        mmr_proof,
                        chunk_proof,
                    },
                ),
                Error::<Test>::ChallengeNotFound
            );
        });
    }

    // ─────────────────────────────────────────────────────────────────────────
    // challenge_replica
    // ─────────────────────────────────────────────────────────────────────────

    #[test]
    fn challenge_replica_uses_last_sync() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            // Two providers — primary (2) and replica (4).
            let primary_addr = b"/ip4/127.0.0.1/tcp/3000".to_vec();
            assert_ok!(StorageProvider::register_provider(
                RuntimeOrigin::signed(2),
                primary_addr.try_into().unwrap(),
                test_public_key(),
                200
            ));
            let replica_addr = b"/ip4/127.0.0.1/tcp/3001".to_vec();
            assert_ok!(StorageProvider::register_provider(
                RuntimeOrigin::signed(4),
                replica_addr.try_into().unwrap(),
                test_public_key(),
                200
            ));
            // Enable replica acceptance via settings update.
            let settings = ProviderSettings {
                min_duration: 0u64,
                max_duration: 1000u64,
                price_per_byte: 0u64,
                accepting_primary: false,
                replica_sync_price: Some(1u64),
                accepting_extensions: true,
                max_capacity: 0,
                min_agreement_bytes: 0,
            };
            assert_ok!(StorageProvider::update_provider_settings(
                RuntimeOrigin::signed(4),
                settings
            ));
            // Create bucket 0 together with the primary (provider 2) agreement
            // by redeeming provider-signed terms — the merged pallet's way to
            // establish a primary, replacing the old request/accept pair.
            let bucket_id = setup_agreement(2, 1, 100, 100);
            debug_assert_eq!(bucket_id, 0);

            // Inject a replica agreement directly with a `last_sync` set. The
            // request_replica_agreement / accept flow has a lot of moving parts
            // unrelated to what's under test here.
            let last_root = H256::repeat_byte(0x42);
            let replica_agreement = StorageAgreement::<Test> {
                agreement_id: Default::default(),
                owner: 1,
                max_bytes: 100,
                payment_locked: 0,
                price_per_byte: 0,
                expires_at: 1000,
                extensions_blocked: false,
                role: ProviderRole::Replica {
                    sync_balance: 100,
                    sync_price: 1,
                    min_sync_interval: 0,
                    last_sync: Some(ReplicaSyncRecord {
                        // commit 4: replica's challenge_replica now uses start_seq
                        commitment: Commitment {
                            mmr_root: last_root,
                            start_seq: 7,
                            leaf_count: 3,
                        },
                        block: 1,
                    }),
                },
                started_at: 1,
                depositor: 1,
                deposit: agreement_deposit(1),
            };
            StorageAgreements::<Test>::insert(0u64, 4u64, replica_agreement);
            StorageProvider::add_agreement_owner(0u64, &1);
            // Provider 4 stats need challenges_received bump infra — bump
            // committed_bytes so the slash path doesn't underflow:
            Providers::<Test>::mutate(4u64, |p| {
                if let Some(p) = p.as_mut() {
                    p.committed_bytes = 100;
                }
            });

            assert_ok!(StorageProvider::challenge_replica(
                RuntimeOrigin::signed(3),
                0,
                4,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));

            let challenge = Challenges::<Test>::get(101, 0).expect("created");
            assert_eq!(challenge.commitment.mmr_root, last_root);
            // start_seq now reflects the value captured at sync time
            // (previously hardcoded 0u64 placeholder).
            assert_eq!(challenge.commitment.start_seq, 7);
        });
    }

    #[test]
    fn challenge_replica_fails_for_primary_provider() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (mmr_root, _, _) = single_chunk_proof(b"chunk-0");
            setup_primary_with_snapshot(mmr_root, 0, 1);
            assert_noop!(
                StorageProvider::challenge_replica(
                    RuntimeOrigin::signed(3),
                    0,
                    2,
                    ChunkLocation {
                        leaf_index: 0,
                        chunk_index: 0,
                    },
                ),
                Error::<Test>::NotReplica
            );
        });
    }

    #[test]
    fn challenge_replica_fails_without_last_sync() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            // Bare bucket 0 (no primary agreement needed for this path).
            let bucket_id = create_bucket(1, 1);
            debug_assert_eq!(bucket_id, 0);
            let replica_addr = b"/ip4/127.0.0.1/tcp/3001".to_vec();
            assert_ok!(StorageProvider::register_provider(
                RuntimeOrigin::signed(4),
                replica_addr.try_into().unwrap(),
                test_public_key(),
                200
            ));
            // Replica agreement without a confirmed sync.
            let replica_agreement = StorageAgreement::<Test> {
                agreement_id: Default::default(),
                owner: 1,
                max_bytes: 100,
                payment_locked: 0,
                price_per_byte: 0,
                expires_at: 1000,
                extensions_blocked: false,
                role: ProviderRole::Replica {
                    sync_balance: 100,
                    sync_price: 1,
                    min_sync_interval: 0,
                    last_sync: None::<ReplicaSyncRecord<u64>>,
                },
                started_at: 1,
                depositor: 1,
                deposit: agreement_deposit(1),
            };
            StorageAgreements::<Test>::insert(bucket_id, 4u64, replica_agreement);
            StorageProvider::add_agreement_owner(bucket_id, &1);

            assert_noop!(
                StorageProvider::challenge_replica(
                    RuntimeOrigin::signed(3),
                    bucket_id,
                    4,
                    ChunkLocation {
                        leaf_index: 0,
                        chunk_index: 0
                    }
                ),
                Error::<Test>::InvalidSyncRoot
            );
        });
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Fix 2 — lifecycle gating + pending-challenge counters
    // ─────────────────────────────────────────────────────────────────────────

    /// Sign a `CommitmentPayload` the way a provider would when quoting an
    /// off-chain commitment, so `challenge_offchain` accepts it.
    fn signed_offchain_commitment(
        provider: u64,
        bucket_id: u64,
        mmr_root: H256,
        start_seq: u64,
        leaf_count: u64,
    ) -> sp_runtime::MultiSignature {
        sign_commitment_by(
            provider,
            bucket_id,
            Commitment {
                mmr_root,
                start_seq,
                leaf_count,
            },
        )
    }

    // Counter lifecycle ───────────────────────────────────────────────────────

    /// `create_challenge` sets the pending counter to 1, and a defended
    /// `respond_to_challenge` (valid proof) returns it to 0.
    #[test]
    fn pending_counter_zero_after_defended_response() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let chunk_data = b"chunk-0".to_vec();
            let (mmr_root, mmr_proof, chunk_proof) = single_chunk_proof(&chunk_data);
            setup_primary_with_snapshot(mmr_root, 0, 1);

            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));
            assert_eq!(pending_challenges(2), 1);

            assert_ok!(StorageProvider::respond_to_challenge(
                RuntimeOrigin::signed(2),
                ChallengeId {
                    deadline: 101u64,
                    index: 0u16,
                },
                ChallengeResponse::Proof {
                    chunk_data: make_chunk_bv(&chunk_data),
                    mmr_proof,
                    chunk_proof,
                },
            ));
            assert_eq!(pending_challenges(2), 0);
        });
    }

    /// A rejected response resolves nothing: the pending counter stays at 1
    /// until the provider answers correctly or the deadline passes.
    #[test]
    fn pending_counter_unchanged_after_rejected_response() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let chunk_data = b"chunk-0".to_vec();
            let (mmr_root, mmr_proof, _) = single_chunk_proof(&chunk_data);
            setup_primary_with_snapshot(mmr_root, 0, 1);

            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));
            assert_eq!(pending_challenges(2), 1);

            let bad_proof = vec![H256::repeat_byte(0xab)];
            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    ChallengeId {
                        deadline: 101u64,
                        index: 0u16,
                    },
                    ChallengeResponse::Proof {
                        chunk_data: make_chunk_bv(&chunk_data),
                        mmr_proof,
                        chunk_proof: bad_proof,
                    },
                ),
                Error::<Test>::InvalidProof
            );
            assert_eq!(pending_challenges(2), 1);
        });
    }

    /// Resolving an expired challenge returns the pending counter to 0.
    #[test]
    fn pending_counter_zero_after_timeout_slash() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (mmr_root, _, _) = single_chunk_proof(b"chunk-0");
            setup_primary_with_snapshot(mmr_root, 0, 1);

            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));
            assert_eq!(pending_challenges(2), 1);

            // Deadline = 1 + ChallengeTimeout(100) = 101; advance past it and
            // resolve.
            System::set_block_number(102);
            assert_ok!(StorageProvider::resolve_expired_challenge(
                RuntimeOrigin::signed(3),
                ChallengeId {
                    deadline: 101,
                    index: 0,
                }
            ));
            assert_eq!(
                Providers::<Test>::get(2).unwrap().stats.challenges_failed,
                1
            );
            assert_eq!(pending_challenges(2), 0);
        });
    }

    // Case B — challenge entry gated on a live agreement ───────────────────────

    /// `challenge_offchain` succeeds while the agreement is live and fails with
    /// `AgreementExpired` once the block reaches `expires_at`.
    #[test]
    fn challenge_offchain_rejects_expired_agreement() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (mmr_root, _, _) = single_chunk_proof(b"chunk-0");
            // setup_agreement uses duration 100 → expires_at = 1 + 100 = 101.
            setup_primary_with_snapshot(mmr_root, 0, 1);

            // While active (block 5 < expires_at 101): a valid signature opens
            // the challenge.
            // The snapshot covers seq 0..1; the challenged leaf is seq 1.
            System::set_block_number(5);
            let sig = signed_offchain_commitment(2, 0, mmr_root, 0, 2);
            assert_ok!(StorageProvider::challenge_offchain(
                RuntimeOrigin::signed(3),
                0,
                2,
                agreement_id_of(2, 0),
                Commitment {
                    mmr_root,
                    start_seq: 0,
                    leaf_count: 2,
                },
                ChunkLocation {
                    leaf_index: 1,
                    chunk_index: 0,
                },
                sig,
            ));

            // At/after expiry the entry is rejected before signature checks, so
            // a dummy signature still surfaces `AgreementExpired`.
            System::set_block_number(101);
            let dummy =
                sp_runtime::MultiSignature::Sr25519(sp_core::sr25519::Signature::from([0u8; 64]));
            assert_noop!(
                StorageProvider::challenge_offchain(
                    RuntimeOrigin::signed(3),
                    0,
                    2,
                    agreement_id_of(2, 0),
                    Commitment {
                        mmr_root,
                        start_seq: 0,
                        leaf_count: 1,
                    },
                    ChunkLocation {
                        leaf_index: 0,
                        chunk_index: 0,
                    },
                    dummy,
                ),
                Error::<Test>::AgreementExpired
            );
        });
    }

    /// `challenge_replica` succeeds while the agreement is live and fails with
    /// `AgreementExpired` once the block reaches `expires_at`.
    #[test]
    fn challenge_replica_rejects_expired_agreement() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let bucket_id = create_bucket(1, 1);
            let replica_addr = b"/ip4/127.0.0.1/tcp/3001".to_vec();
            assert_ok!(StorageProvider::register_provider(
                RuntimeOrigin::signed(4),
                replica_addr.try_into().unwrap(),
                test_public_key(),
                200
            ));
            // Replica agreement expiring at block 50, with a confirmed sync so
            // the role carries a usable `last_sync` root.
            let replica_agreement = StorageAgreement::<Test> {
                agreement_id: Default::default(),
                owner: 1,
                max_bytes: 100,
                payment_locked: 0,
                price_per_byte: 0,
                expires_at: 50,
                extensions_blocked: false,
                role: ProviderRole::Replica {
                    sync_balance: 100,
                    sync_price: 1,
                    min_sync_interval: 0,
                    last_sync: Some(ReplicaSyncRecord {
                        commitment: Commitment {
                            mmr_root: H256::repeat_byte(0xAB),
                            start_seq: 0,
                            leaf_count: 10,
                        },
                        block: 1u64,
                    }),
                },
                started_at: 1,
                depositor: 1,
                deposit: agreement_deposit(1),
            };
            StorageAgreements::<Test>::insert(bucket_id, 4u64, replica_agreement);
            StorageProvider::add_agreement_owner(bucket_id, &1);

            // Active (block 10 < expires_at 50): challenge opens.
            System::set_block_number(10);
            assert_ok!(StorageProvider::challenge_replica(
                RuntimeOrigin::signed(3),
                bucket_id,
                4,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));

            // At expiry (block 50 == expires_at): rejected.
            System::set_block_number(50);
            assert_noop!(
                StorageProvider::challenge_replica(
                    RuntimeOrigin::signed(3),
                    bucket_id,
                    4,
                    ChunkLocation {
                        leaf_index: 0,
                        chunk_index: 0
                    }
                ),
                Error::<Test>::AgreementExpired
            );
        });
    }

    // Bucket deletion with an open challenge ──────────────────────────────────

    /// The agreement on bucket 0 expires at block 101, the deadline of a
    /// challenge opened at block 1. At block `at` (in the settlement window)
    /// the owner settles the agreement and deletes the bucket. The challenge
    /// stays open.
    fn settle_and_delete_bucket(at: u64) {
        System::set_block_number(at);
        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            0,
            2,
            EndAction::Pay
        ));
        assert_ok!(StorageProvider::delete_bucket(RuntimeOrigin::signed(1), 0));
        assert!(Buckets::<Test>::get(0).is_none());
        assert!(Challenges::<Test>::get(101, 0).is_some());
        assert_eq!(pending_challenges(2), 1);
        assert_ok!(StorageProvider::do_try_state());
    }

    /// Resolve the expired challenge `id` on the deleted bucket 0 and check
    /// that nothing is slashed: the challenger gets the whole deposit back
    /// and the provider's pending counter drops.
    fn resolve_and_assert_cancelled(id: ChallengeId<u64>) {
        assert_eq!(held(HoldReason::ChallengeDeposit, 3), 100);
        let challenger_free = Balances::free_balance(3);

        assert_ok!(StorageProvider::resolve_expired_challenge(
            RuntimeOrigin::signed(5),
            id
        ));

        let provider = Providers::<Test>::get(2).unwrap();
        assert_eq!(provider.stake, 200);
        assert_eq!(provider.stats.challenges_failed, 0);
        assert_eq!(pending_challenges(2), 0);
        assert_eq!(held(HoldReason::ChallengeDeposit, 3), 0);
        assert_eq!(Balances::free_balance(3), challenger_free + 100);
        assert!(Challenges::<Test>::get(101, 0).is_none());
        System::assert_has_event(
            Event::<Test>::ChallengeCancelled {
                challenge_id: id,
                bucket_id: 0,
                provider: 2,
                challenger: 3,
                deposit: 100,
            }
            .into(),
        );
        assert_ok!(StorageProvider::do_try_state());
    }

    /// `delete_bucket` succeeds while a challenge on the bucket is open. After
    /// the deadline the challenge slashes nothing.
    #[test]
    fn expired_challenge_on_a_deleted_bucket_is_cancelled() {
        new_test_ext().execute_with(|| {
            let id = open_challenge();
            settle_and_delete_bucket(101);

            System::set_block_number(102);
            resolve_and_assert_cancelled(id);
        });
    }

    /// The challenge also slashes nothing when the bucket is deleted after
    /// the deadline and before `resolve_expired_challenge`.
    #[test]
    fn challenge_is_cancelled_when_the_bucket_is_deleted_after_the_deadline() {
        new_test_ext().execute_with(|| {
            let id = open_challenge();
            settle_and_delete_bucket(120);

            resolve_and_assert_cancelled(id);
        });
    }

    /// A chunk proof defends a challenge on a deleted bucket: the pallet
    /// checks the proof against the commitment stored in the challenge.
    #[test]
    fn proof_defends_a_challenge_on_a_deleted_bucket() {
        new_test_ext().execute_with(|| {
            let id = open_challenge();
            let chunk_data = b"chunk-0".to_vec();
            let (_, mmr_proof, chunk_proof) = single_chunk_proof(&chunk_data);
            settle_and_delete_bucket(101);

            assert_ok!(StorageProvider::respond_to_challenge(
                RuntimeOrigin::signed(2),
                id,
                ChallengeResponse::Proof {
                    chunk_data: make_chunk_bv(&chunk_data),
                    mmr_proof,
                    chunk_proof,
                },
            ));
            assert!(Challenges::<Test>::get(101, 0).is_none());
            assert_eq!(pending_challenges(2), 0);
            assert_eq!(Providers::<Test>::get(2).unwrap().stake, 200);
            // Challenger 3 is not a member of the bucket, so its deposit pays
            // the whole response cost.
            assert_eq!(held(HoldReason::ChallengeDeposit, 3), 0);
            System::assert_has_event(
                Event::<Test>::ChallengeDefended {
                    challenge_id: id,
                    provider: 2,
                    response_time_blocks: 100,
                    challenger_cost: 100,
                    provider_cost: 0,
                }
                .into(),
            );
            assert_ok!(StorageProvider::do_try_state());
        });
    }

    /// `ChunkOutOfRange` defends a challenge on a deleted bucket: it reads
    /// only the commitment stored in the challenge.
    #[test]
    fn chunk_out_of_range_defends_a_challenge_on_a_deleted_bucket() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (mmr_root, mmr_proof, _) = single_chunk_proof(b"chunk-0");
            setup_primary_with_snapshot(mmr_root, 0, 1);
            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 1,
                },
            ));
            settle_and_delete_bucket(101);

            assert_ok!(StorageProvider::respond_to_challenge(
                RuntimeOrigin::signed(2),
                ChallengeId {
                    deadline: 101,
                    index: 0,
                },
                ChallengeResponse::ChunkOutOfRange { mmr_proof },
            ));
            assert!(Challenges::<Test>::get(101, 0).is_none());
            assert_eq!(pending_challenges(2), 0);
            assert_eq!(Providers::<Test>::get(2).unwrap().stake, 200);
            assert_eq!(held(HoldReason::ChallengeDeposit, 3), 0);
        });
    }

    /// `Deleted` and `Superseded` read the bucket. Claims that are valid
    /// while the bucket exists are rejected once it is deleted, and the
    /// challenge stays open.
    #[test]
    fn deleted_and_superseded_are_rejected_on_a_deleted_bucket() {
        use frame_support::storage::{with_transaction, TransactionOutcome};
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (snap_root, _, _) = single_chunk_proof(b"chunk-0");
            // The snapshot covers seq 0..1, so seq 1 is past its end.
            setup_primary_with_snapshot(snap_root, 0, 1);
            let id = open_offchain_challenge(OFFCHAIN_FORK, 1);
            // Run a response and discard its storage changes.
            let dry_run = |response: ChallengeResponse<Test>| {
                with_transaction(|| {
                    TransactionOutcome::Rollback(StorageProvider::respond_to_challenge(
                        RuntimeOrigin::signed(2),
                        id,
                        response,
                    ))
                })
            };
            // A deletion that starts past seq 1: `Deleted` is valid.
            set_snapshot(Commitment {
                mmr_root: H256::repeat_byte(0x77),
                start_seq: 2,
                leaf_count: 0,
            });
            assert_ok!(dry_run(ChallengeResponse::Deleted));
            // A later checkpoint with another root covers seq 1: `Superseded`
            // is valid.
            set_snapshot(Commitment {
                mmr_root: H256::repeat_byte(0x11),
                start_seq: 0,
                leaf_count: 2,
            });
            assert_ok!(dry_run(ChallengeResponse::Superseded));

            settle_and_delete_bucket(101);

            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    id,
                    ChallengeResponse::Deleted,
                ),
                Error::<Test>::InvalidDeletionClaim
            );
            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    id,
                    ChallengeResponse::Superseded,
                ),
                Error::<Test>::InvalidSupersededClaim
            );
            assert_challenge_still_open();
        });
    }

    // Settlement with an open challenge ────────────────────────────────────────

    /// `end_agreement` succeeds while a challenge is open. The challenge
    /// remains, and the provider's response settles it without the agreement.
    #[test]
    fn end_agreement_succeeds_with_an_open_challenge() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let chunk_data = b"chunk-0".to_vec();
            let (mmr_root, mmr_proof, chunk_proof) = single_chunk_proof(&chunk_data);
            // Bucket 0 owned by 1, provider 2, expires_at = 1 + 100 = 101.
            setup_primary_with_snapshot(mmr_root, 0, 1);

            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));

            // Early end by the admin while the challenge is open.
            assert_ok!(StorageProvider::end_agreement(
                RuntimeOrigin::signed(1),
                0,
                2,
                EndAction::Pay
            ));
            assert!(StorageAgreements::<Test>::get(0, 2).is_none());
            assert_ok!(StorageProvider::do_try_state());

            assert_ok!(StorageProvider::respond_to_challenge(
                RuntimeOrigin::signed(2),
                ChallengeId {
                    deadline: 101u64,
                    index: 0u16,
                },
                ChallengeResponse::Proof {
                    chunk_data: make_chunk_bv(&chunk_data),
                    mmr_proof,
                    chunk_proof,
                },
            ));
            assert_eq!(pending_challenges(2), 0);
        });
    }

    /// `Deleted` reads only the bucket's snapshot, so it is still valid after
    /// the agreement ends.
    #[test]
    fn deleted_is_accepted_after_the_agreement_ends() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (snap_root, _, _) = single_chunk_proof(b"chunk-0");
            // The snapshot covers seq 0..1, so seq 1 is past its end.
            setup_primary_with_snapshot(snap_root, 0, 1);
            let id = open_offchain_challenge(OFFCHAIN_FORK, 1);

            assert_ok!(StorageProvider::end_agreement(
                RuntimeOrigin::signed(1),
                0,
                2,
                EndAction::Pay
            ));
            assert!(StorageAgreements::<Test>::get(0, 2).is_none());

            // A deletion that starts past seq 1.
            set_snapshot(Commitment {
                mmr_root: H256::repeat_byte(0x77),
                start_seq: 2,
                leaf_count: 0,
            });
            assert_ok!(StorageProvider::respond_to_challenge(
                RuntimeOrigin::signed(2),
                id,
                ChallengeResponse::Deleted,
            ));
            assert_eq!(pending_challenges(2), 0);
        });
    }

    /// `claim_expired_agreement` pays the provider while a challenge is
    /// open. The challenge keeps the stake locked, and its timeout slashes
    /// the stake after the payment.
    #[test]
    fn claim_expired_agreement_succeeds_with_an_open_challenge() {
        new_test_ext().execute_with(|| {
            // Escrow 1000, expires_at 101.
            let bucket_id = setup_priced_with_snapshot();

            // Deadline 200.
            System::set_block_number(100);
            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                bucket_id,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));

            // Past expiry (101) + SettlementTimeout (50) = 151, and before the
            // challenge deadline.
            System::set_block_number(152);
            let provider_free = Balances::free_balance(2);
            assert_ok!(StorageProvider::claim_expired_agreement(
                RuntimeOrigin::signed(2),
                bucket_id,
                2
            ));
            assert!(StorageAgreements::<Test>::get(bucket_id, 2).is_none());
            assert_eq!(held(HoldReason::AgreementPayment, 1), 0);
            assert_eq!(Balances::free_balance(2), provider_free + 1_000);

            assert_noop!(
                StorageProvider::deregister_provider(RuntimeOrigin::signed(2)),
                Error::<Test>::ProviderHasPendingChallenges
            );
            System::set_block_number(201);
            assert_ok!(StorageProvider::resolve_expired_challenge(
                RuntimeOrigin::signed(3),
                ChallengeId {
                    deadline: 200,
                    index: 0,
                }
            ));
            assert_eq!(Providers::<Test>::get(2).unwrap().stake, 0);
        });
    }

    // Deregister race ──────────────────────────────────────────────────────────

    /// After its last agreement ends, a provider with an open challenge
    /// cannot deregister: `deregister_provider` fails with
    /// `ProviderHasPendingChallenges` and succeeds once the challenge is
    /// resolved.
    #[test]
    fn deregister_provider_blocked_while_challenge_pending() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (mmr_root, _, _) = single_chunk_proof(b"chunk-0");
            setup_primary_with_snapshot(mmr_root, 0, 1);

            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));
            assert_eq!(pending_challenges(2), 1);

            assert_ok!(StorageProvider::end_agreement(
                RuntimeOrigin::signed(1),
                0,
                2,
                EndAction::Pay
            ));

            assert_noop!(
                StorageProvider::deregister_provider(RuntimeOrigin::signed(2)),
                Error::<Test>::ProviderHasPendingChallenges
            );

            System::set_block_number(102);
            assert_ok!(StorageProvider::resolve_expired_challenge(
                RuntimeOrigin::signed(2),
                ChallengeId {
                    deadline: 101,
                    index: 0,
                }
            ));
            assert_eq!(pending_challenges(2), 0);

            assert_ok!(StorageProvider::deregister_provider(RuntimeOrigin::signed(
                2
            )));
            assert!(Providers::<Test>::get(2).is_none());
        });
    }

    /// A challenge opened under an ended agreement slashes the provider at
    /// the deadline, also after the provider joined the bucket again. The new
    /// agreement remains.
    #[test]
    fn timeout_slashes_a_provider_that_joined_the_bucket_again() {
        new_test_ext().execute_with(|| {
            let challenge_id = open_challenge();
            let ended_id = agreement_id_of(2, 0);
            assert_ok!(StorageProvider::end_agreement(
                RuntimeOrigin::signed(1),
                0,
                2,
                EndAction::Pay
            ));
            setup_added_primary(2, 1, 0, 50, 100);
            let current_id = agreement_id_of(2, 0);
            assert_ne!(current_id, ended_id);
            assert_eq!(
                Challenges::<Test>::get(101, 0).unwrap().agreement_id,
                ended_id
            );
            assert_eq!(pending_challenges(2), 1);

            System::set_block_number(102);
            assert_ok!(StorageProvider::resolve_expired_challenge(
                RuntimeOrigin::signed(3),
                challenge_id
            ));
            assert_eq!(pending_challenges(2), 0);
            assert_eq!(Providers::<Test>::get(2).unwrap().stake, 0);
            assert_eq!(agreement_id_of(2, 0), current_id);
            assert!(StorageAgreements::<Test>::contains_key(0, 2));
            assert_ok!(StorageProvider::do_try_state());
        });
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Leaf-index binding: a challenge is bound to the exact (leaf_index,
    // leaf_count), so a response must prove *that* leaf.
    // ─────────────────────────────────────────────────────────────────────────

    /// A challenge on a leaf the commitment does not cover is rejected at
    /// creation instead of resolving by timeout slash.
    #[test]
    fn challenge_rejects_out_of_range_leaf_index() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (mmr_root, _, _) = single_chunk_proof(b"chunk-0");
            setup_primary_with_snapshot(mmr_root, 0, 10);

            for out_of_range in [10u64, 99] {
                assert_noop!(
                    StorageProvider::challenge_checkpoint(
                        RuntimeOrigin::signed(3),
                        0,
                        2,
                        ChunkLocation {
                            leaf_index: out_of_range,
                            chunk_index: 0,
                        },
                    ),
                    Error::<Test>::LeafNotInCommitment
                );
            }
            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 9,
                    chunk_index: 0,
                },
            ));
        });
    }

    /// A two-leaf MMR of single-chunk leaves: the root and, per leaf, its
    /// chunk and `MmrLeaf`.
    fn two_leaf_mmr() -> (H256, [(Vec<u8>, MmrLeaf); 2]) {
        let chunk0 = b"file0".to_vec();
        let chunk1 = b"file1".to_vec();
        let leaf0 = MmrLeaf {
            leaf_version: storage_primitives::LEAF_VERSION,
            data_root: storage_primitives::hash_leaf(&chunk0),
            data_size: 5,
        };
        let leaf1 = MmrLeaf {
            leaf_version: storage_primitives::LEAF_VERSION,
            data_root: storage_primitives::hash_leaf(&chunk1),
            data_size: 5,
        };
        let root = mmr::root(&[leaf0.clone(), leaf1.clone()]).unwrap();
        (root, [(chunk0, leaf0), (chunk1, leaf1)])
    }

    /// MMR proof of leaf `index` of `two_leaf_mmr`.
    fn two_leaf_mmr_proof(leaves: &[(Vec<u8>, MmrLeaf); 2], index: usize) -> MmrProof {
        let mmr_leaves: Vec<MmrLeaf> = leaves.iter().map(|(_, leaf)| leaf.clone()).collect();
        mmr::proof(&mmr_leaves, index as u64).unwrap().unwrap().1
    }

    /// `Proof` response for leaf `index` of `two_leaf_mmr`.
    fn two_leaf_proof(leaves: &[(Vec<u8>, MmrLeaf); 2], index: usize) -> ChallengeResponse<Test> {
        ChallengeResponse::Proof {
            chunk_data: make_chunk_bv(&leaves[index].0),
            mmr_proof: two_leaf_mmr_proof(leaves, index),
            chunk_proof: vec![],
        }
    }

    /// A `ChunkOutOfRange` response defends a challenge whose `chunk_index` is
    /// at or past the leaf's chunk count: the leaf has no such chunk, so no
    /// `Proof` exists, and without this response the provider would be
    /// slashed on timeout.
    #[test]
    fn chunk_out_of_range_defends_a_challenge_past_the_last_chunk() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (mmr_root, mmr_proof, _) = single_chunk_proof(b"chunk-0");
            setup_primary_with_snapshot(mmr_root, 0, 1);

            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 1,
                },
            ));
            assert_ok!(StorageProvider::respond_to_challenge(
                RuntimeOrigin::signed(2),
                ChallengeId {
                    deadline: 101u64,
                    index: 0u16,
                },
                ChallengeResponse::ChunkOutOfRange { mmr_proof },
            ));

            assert!(Challenges::<Test>::get(101, 0).is_none());
            let provider = Providers::<Test>::get(2).unwrap();
            assert_eq!(provider.stake, 200);
            assert_eq!(provider.stats.challenges_failed, 0);
        });
    }

    /// `ChunkOutOfRange` is rejected when the leaf has the challenged chunk:
    /// the provider has to send that chunk.
    #[test]
    fn chunk_out_of_range_rejects_an_index_the_leaf_has() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (mmr_root, mmr_proof, _) = single_chunk_proof(b"chunk-0");
            setup_primary_with_snapshot(mmr_root, 0, 1);

            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));
            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    ChallengeId {
                        deadline: 101u64,
                        index: 0u16,
                    },
                    ChallengeResponse::ChunkOutOfRange { mmr_proof },
                ),
                Error::<Test>::InvalidProof
            );
        });
    }

    /// A leaf with `data_size == 0` has no chunks: no `Proof` verifies for
    /// chunk index 0, and `ChunkOutOfRange` defends the challenge.
    #[test]
    fn empty_leaf_is_defended_by_chunk_out_of_range() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (mmr_root, mmr_proof) = single_leaf_mmr(hash_leaf(&[]), 0);
            setup_primary_with_snapshot(mmr_root, 0, 1);

            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
            ));
            let challenge_id = ChallengeId {
                deadline: 101u64,
                index: 0u16,
            };
            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    challenge_id,
                    ChallengeResponse::Proof {
                        chunk_data: make_chunk_bv(&[]),
                        mmr_proof: mmr_proof.clone(),
                        chunk_proof: vec![],
                    },
                ),
                Error::<Test>::InvalidProof
            );
            assert_ok!(StorageProvider::respond_to_challenge(
                RuntimeOrigin::signed(2),
                challenge_id,
                ChallengeResponse::ChunkOutOfRange { mmr_proof },
            ));

            assert!(Challenges::<Test>::get(101, 0).is_none());
            assert_eq!(
                Providers::<Test>::get(2).unwrap().stats.challenges_failed,
                0
            );
        });
    }

    /// `ChunkOutOfRange` is bound to the challenged `leaf_index`: the proof of
    /// another leaf is rejected even when that leaf has no such chunk either,
    /// so a provider cannot pick a shorter leaf to claim the index is out of
    /// range.
    #[test]
    fn chunk_out_of_range_binds_leaf_index() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (root, leaves) = two_leaf_mmr();
            setup_primary_with_snapshot(root, 0, 2);

            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 1,
                },
            ));
            let challenge_id = ChallengeId {
                deadline: 101u64,
                index: 0u16,
            };
            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    challenge_id,
                    ChallengeResponse::ChunkOutOfRange {
                        mmr_proof: two_leaf_mmr_proof(&leaves, 1),
                    },
                ),
                Error::<Test>::InvalidProof
            );
            assert_ok!(StorageProvider::respond_to_challenge(
                RuntimeOrigin::signed(2),
                challenge_id,
                ChallengeResponse::ChunkOutOfRange {
                    mmr_proof: two_leaf_mmr_proof(&leaves, 0),
                },
            ));
        });
    }

    /// A `Proof` is bound to the challenged `leaf_index`: a proof that is
    /// valid for a different leaf of the same MMR is rejected and the challenge
    /// stays open; the challenged leaf's own proof defends it.
    #[test]
    fn respond_to_challenge_proof_binds_leaf_index() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            let (root, leaves) = two_leaf_mmr();
            setup_primary_with_snapshot(root, 0, 2);

            assert_ok!(StorageProvider::challenge_checkpoint(
                RuntimeOrigin::signed(3),
                0,
                2,
                ChunkLocation {
                    leaf_index: 1,
                    chunk_index: 0,
                },
            ));
            let id = ChallengeId {
                deadline: 101u64,
                index: 0u16,
            };
            assert_eq!(
                Challenges::<Test>::get(101, 0)
                    .unwrap()
                    .commitment
                    .leaf_count,
                2
            );

            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    id,
                    two_leaf_proof(&leaves, 0),
                ),
                Error::<Test>::InvalidProof
            );
            assert_challenge_still_open();

            assert_ok!(StorageProvider::respond_to_challenge(
                RuntimeOrigin::signed(2),
                id,
                two_leaf_proof(&leaves, 1),
            ));
            assert!(Challenges::<Test>::get(101, 0).is_none());
        });
    }

    /// `challenge_offchain` binds the signed `leaf_count` onto the challenge,
    /// so a substituted proof for another leaf is rejected there too.
    #[test]
    fn challenge_offchain_binds_signed_leaf_count() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            register_provider(2, 200);
            let bucket_id = setup_agreement(2, 1, 50, 200);
            let (root, leaves) = two_leaf_mmr();

            let sig = signed_offchain_commitment(2, bucket_id, root, 0, 2);
            assert_ok!(StorageProvider::challenge_offchain(
                RuntimeOrigin::signed(3),
                bucket_id,
                2,
                agreement_id_of(2, bucket_id),
                Commitment {
                    mmr_root: root,
                    start_seq: 0,
                    leaf_count: 2,
                },
                ChunkLocation {
                    leaf_index: 1,
                    chunk_index: 0,
                },
                sig,
            ));
            assert_eq!(
                Challenges::<Test>::get(101, 0)
                    .unwrap()
                    .commitment
                    .leaf_count,
                2
            );

            assert_noop!(
                StorageProvider::respond_to_challenge(
                    RuntimeOrigin::signed(2),
                    ChallengeId {
                        deadline: 101u64,
                        index: 0u16,
                    },
                    two_leaf_proof(&leaves, 0),
                ),
                Error::<Test>::InvalidProof
            );
            assert_challenge_still_open();
        });
    }

    /// The signed `leaf_count` cannot be forged: a different `leaf_count` than
    /// the one signed changes the reconstructed payload, so the signature check
    /// fails.
    #[test]
    fn challenge_offchain_rejects_leaf_count_not_signed() {
        new_test_ext().execute_with(|| {
            System::set_block_number(1);
            register_provider(2, 200);
            let bucket_id = setup_agreement(2, 1, 50, 200);

            let root = H256::repeat_byte(0xAB);
            let sig = signed_offchain_commitment(2, bucket_id, root, 0, 2);
            assert_noop!(
                StorageProvider::challenge_offchain(
                    RuntimeOrigin::signed(3),
                    bucket_id,
                    2,
                    agreement_id_of(2, bucket_id),
                    Commitment {
                        mmr_root: root,
                        start_seq: 0,
                        leaf_count: 3,
                    },
                    ChunkLocation {
                        leaf_index: 1,
                        chunk_index: 0,
                    },
                    sig,
                ),
                Error::<Test>::InvalidSignature
            );
        });
    }
}

/// A commitment is void once its agreement ends. A provider that left and
/// joined again cannot be challenged on a commitment it signed under the
/// ended agreement.
#[test]
fn challenge_offchain_rejects_a_commitment_of_an_ended_agreement() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 100);
        let commitment = Commitment {
            mmr_root: H256::repeat_byte(0xAB),
            start_seq: 0,
            leaf_count: 10,
        };
        let ended_id = agreement_id_of(2, bucket_id);
        let ended_signature = sign_commitment_by(2, bucket_id, commitment);

        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            storage_primitives::EndAction::Pay
        ));
        setup_added_primary(2, 1, bucket_id, 50, 100);
        let current_id = agreement_id_of(2, bucket_id);
        assert_ne!(current_id, ended_id);

        let challenge = |agreement_id, signature| {
            StorageProvider::challenge_offchain(
                RuntimeOrigin::signed(3),
                bucket_id,
                2,
                agreement_id,
                commitment,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
                signature,
            )
        };
        // Named by its own id, the ended agreement is not the current one.
        assert_noop!(
            challenge(ended_id, ended_signature.clone()),
            Error::<Test>::AgreementNotFound
        );
        // Named by the current id, the signature does not match.
        assert_noop!(
            challenge(current_id, ended_signature),
            Error::<Test>::InvalidSignature
        );

        let signature = sign_commitment_by(2, bucket_id, commitment);
        assert_ok!(challenge(current_id, signature));
        let (_, _, stored) = Challenges::<Test>::iter().next().unwrap();
        assert_eq!(stored.agreement_id, current_id);
    });
}

/// `challenge_offchain` rejects a signature over another chain's payload,
/// another payload version, or a `ReplicaSyncPayload` with the same root.
#[test]
fn challenge_offchain_rejects_signatures_over_other_payloads() {
    new_test_ext().execute_with(|| {
        use codec::Encode;
        use sp_core::Pair as _;

        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 100);
        let agreement_id = agreement_id_of(2, bucket_id);
        let commitment = Commitment {
            mmr_root: H256::repeat_byte(0xAB),
            start_seq: 0,
            leaf_count: 10,
        };
        let challenge = |signature| {
            StorageProvider::challenge_offchain(
                RuntimeOrigin::signed(3),
                bucket_id,
                2,
                agreement_id,
                commitment,
                ChunkLocation {
                    leaf_index: 0,
                    chunk_index: 0,
                },
                signature,
            )
        };

        let payload = |genesis_hash| {
            storage_primitives::CommitmentPayload::new(
                genesis_hash,
                bucket_id,
                agreement_id,
                commitment,
            )
        };
        let sign = |payload: &storage_primitives::CommitmentPayload| {
            sp_runtime::MultiSignature::Sr25519(provider_signer(2).sign(&payload.encode()))
        };

        assert_noop!(
            challenge(sign(&payload(H256::repeat_byte(0x01)))),
            Error::<Test>::InvalidSignature
        );

        let mut other_version = payload(crate::Pallet::<Test>::genesis_hash());
        other_version.version = other_version.version.wrapping_add(1);
        assert_noop!(
            challenge(sign(&other_version)),
            Error::<Test>::InvalidSignature
        );

        let mut roots = [None; 7];
        roots[0] = Some(commitment.mmr_root);
        let sync_signature = sign_sync_roots(2, bucket_id, &roots);
        assert_noop!(challenge(sync_signature), Error::<Test>::InvalidSignature);

        assert_ok!(challenge(sign(&payload(
            crate::Pallet::<Test>::genesis_hash()
        ))));
    });
}
