// SPDX-License-Identifier: Apache-2.0

use super::*;
use sp_core::H256;
use storage_primitives::{agreement_term::ReplicaTerms, Commitment};

fn setup_provider_with_replicas(provider: u64, stake: u64) {
    register_provider_with_settings(
        provider,
        stake,
        ProviderSettings {
            accepting_primary: true,
            replica_sync_price: Some(10),
            ..Default::default()
        },
    );
}

#[test]
fn add_replica_provider_works() {
    new_test_ext().execute_with(|| {
        setup_provider_with_replicas(2, 200);
        let bucket_id = create_bucket(1, 1);

        let balance_before = Balances::free_balance(1);

        setup_replica_agreement(
            2,
            1,
            bucket_id,
            50,
            100,
            ReplicaTerms {
                sync_balance: 100,
                min_sync_interval: 10,
                sync_price: 10,
            },
        );

        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        assert!(matches!(agreement.role, ProviderRole::Replica { .. }));
        // sync_balance (price is 0, so only the sync balance) is escrowed and
        // the agreement's storage deposit is held.
        assert_eq!(held(HoldReason::AgreementPayment, 1), 100);
        assert_eq!(Balances::free_balance(1), balance_before - 100 - 10);
    });
}

#[test]
fn add_replica_provider_fails_no_replica_sync_price() {
    new_test_ext().execute_with(|| {
        // Provider without replica_sync_price
        register_provider(2, 200);
        let bucket_id = create_bucket(1, 1);

        // The sync-price check runs after the owner's nonce counter
        // advances, so storage is mutated even on failure — assert the
        // error only.
        let (terms, sig) = signed_replica_terms(
            2,
            1,
            bucket_id,
            50,
            100,
            ReplicaTerms {
                sync_balance: 100,
                min_sync_interval: 10,
                sync_price: 10,
            },
        );
        assert_err!(
            StorageProvider::add_replica_provider(
                RuntimeOrigin::signed(1),
                bucket_id,
                2,
                terms,
                sig
            ),
            Error::<Test>::ProviderNotAcceptingReplicas
        );
    });
}

#[test]
fn add_replica_provider_fails_duplicate() {
    new_test_ext().execute_with(|| {
        setup_provider_with_replicas(2, 200);
        let bucket_id = create_bucket(1, 1);

        setup_replica_agreement(
            2,
            1,
            bucket_id,
            50,
            100,
            ReplicaTerms {
                sync_balance: 100,
                min_sync_interval: 10,
                sync_price: 10,
            },
        );

        // A second quote (fresh nonce) for the same (bucket, provider)
        // pair is rejected before any state changes.
        let (terms, sig) = signed_replica_terms(
            2,
            1,
            bucket_id,
            50,
            100,
            ReplicaTerms {
                sync_balance: 100,
                min_sync_interval: 10,
                sync_price: 10,
            },
        );
        assert_noop!(
            StorageProvider::add_replica_provider(
                RuntimeOrigin::signed(1),
                bucket_id,
                2,
                terms,
                sig
            ),
            Error::<Test>::AgreementAlreadyExists
        );
    });
}

#[test]
fn add_replica_provider_fails_bucket_not_found() {
    new_test_ext().execute_with(|| {
        setup_provider_with_replicas(2, 200);

        let (terms, sig) = signed_replica_terms(
            2,
            1,
            999, // non-existent bucket
            50,
            100,
            ReplicaTerms {
                sync_balance: 100,
                min_sync_interval: 10,
                sync_price: 10,
            },
        );
        assert_noop!(
            StorageProvider::add_replica_provider(RuntimeOrigin::signed(1), 999, 2, terms, sig),
            Error::<Test>::BucketNotFound
        );
    });
}

#[test]
fn add_replica_provider_fails_terms_bucket_mismatch() {
    new_test_ext().execute_with(|| {
        setup_provider_with_replicas(2, 200);
        let bucket_id = create_bucket(1, 1);
        let other_bucket = create_bucket(1, 1);

        // Quote bound to a different bucket than the extrinsic targets.
        let (terms, sig) = signed_replica_terms(
            2,
            1,
            other_bucket,
            50,
            100,
            ReplicaTerms {
                sync_balance: 100,
                min_sync_interval: 10,
                sync_price: 10,
            },
        );
        assert_noop!(
            StorageProvider::add_replica_provider(
                RuntimeOrigin::signed(1),
                bucket_id,
                2,
                terms,
                sig
            ),
            Error::<Test>::TermsBucketMismatch
        );
    });
}

#[test]
fn add_replica_provider_fails_missing_replica_terms() {
    new_test_ext().execute_with(|| {
        setup_provider_with_replicas(2, 200);
        let bucket_id = create_bucket(1, 1);

        // Bucket-bound terms without replica params.
        let pair = provider_signer(2);
        let terms = primary_terms(1, BucketTarget::Existing(bucket_id), 50, 100, 0);
        let sig = sign_terms(&pair, &terms);

        assert_noop!(
            StorageProvider::add_replica_provider(
                RuntimeOrigin::signed(1),
                bucket_id,
                2,
                terms,
                sig
            ),
            Error::<Test>::MissingReplicaTerms
        );
    });
}

#[test]
fn confirm_replica_sync_fails_not_replica() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);

        let roots = [None; 7];
        assert_noop!(
            StorageProvider::confirm_replica_sync(
                RuntimeOrigin::signed(2),
                bucket_id,
                roots,
                sign_sync_roots(2, bucket_id, &roots),
            ),
            Error::<Test>::NotReplica
        );
    });
}

#[test]
fn top_up_replica_sync_balance_fails_not_replica() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);

        assert_noop!(
            StorageProvider::top_up_replica_sync_balance(
                RuntimeOrigin::signed(1),
                bucket_id,
                2,
                100
            ),
            Error::<Test>::NotReplica
        );
    });
}

/// Only the owner can extend when the provider's sync price is higher than
/// the agreement's.
#[test]
fn extend_agreement_with_higher_sync_price_is_owner_only() {
    new_test_ext().execute_with(|| {
        setup_provider_with_replicas(2, 200);
        register_provider(3, 200);
        let bucket_id = setup_agreement(3, 1, 50, 200);
        setup_replica_agreement(2, 1, bucket_id, 50, 200, replica_params());

        // At the unchanged sync price a non-owner can still extend.
        assert_ok!(StorageProvider::extend_agreement(
            RuntimeOrigin::signed(3),
            bucket_id,
            2,
            50,
            10_000
        ));

        // The provider raises its sync price and keeps the price per byte.
        let mut settings = Providers::<Test>::get(2).unwrap().settings;
        settings.replica_sync_price = Some(100);
        assert_ok!(StorageProvider::update_provider_settings(
            RuntimeOrigin::signed(2),
            settings,
        ));

        // A non-owner (here the provider) cannot extend at the higher price.
        assert_noop!(
            StorageProvider::extend_agreement(RuntimeOrigin::signed(2), bucket_id, 2, 50, 10_000),
            Error::<Test>::NotAgreementOwner
        );

        assert_ok!(StorageProvider::extend_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            50,
            10_000
        ));
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        assert!(matches!(
            agreement.role,
            ProviderRole::Replica {
                sync_price: 100,
                ..
            }
        ));
    });
}

/// A higher sync price does not restrict the extension of a primary
/// agreement: the sync price applies to replicas only.
#[test]
fn extend_primary_agreement_ignores_a_higher_sync_price() {
    new_test_ext().execute_with(|| {
        setup_provider_with_replicas(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);

        let mut settings = Providers::<Test>::get(2).unwrap().settings;
        settings.replica_sync_price = Some(100);
        assert_ok!(StorageProvider::update_provider_settings(
            RuntimeOrigin::signed(2),
            settings,
        ));

        assert_ok!(StorageProvider::extend_agreement(
            RuntimeOrigin::signed(3),
            bucket_id,
            2,
            50,
            10_000
        ));
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        assert!(matches!(agreement.role, ProviderRole::Primary));
    });
}

/// A non-owner can extend a replica agreement after the provider lowers its
/// sync price; the agreement takes the lower price.
#[test]
fn extend_agreement_with_lower_sync_price_is_permissionless() {
    new_test_ext().execute_with(|| {
        setup_provider_with_replicas(2, 200);
        register_provider(3, 200);
        let bucket_id = setup_agreement(3, 1, 50, 200);
        setup_replica_agreement(2, 1, bucket_id, 50, 200, replica_params());

        let mut settings = Providers::<Test>::get(2).unwrap().settings;
        settings.replica_sync_price = Some(5);
        assert_ok!(StorageProvider::update_provider_settings(
            RuntimeOrigin::signed(2),
            settings,
        ));

        assert_ok!(StorageProvider::extend_agreement(
            RuntimeOrigin::signed(3),
            bucket_id,
            2,
            50,
            10_000
        ));
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        assert!(matches!(
            agreement.role,
            ProviderRole::Replica { sync_price: 5, .. }
        ));
    });
}

#[test]
fn top_up_replica_sync_balance_works() {
    new_test_ext().execute_with(|| {
        setup_provider_with_replicas(2, 200);

        // Need a primary provider first for the bucket
        register_provider(3, 200);
        let bucket_id = setup_agreement(3, 1, 50, 200);

        setup_replica_agreement(
            2,
            1,
            bucket_id,
            50,
            200,
            ReplicaTerms {
                sync_balance: 100,
                min_sync_interval: 10,
                sync_price: 10,
            },
        );

        let agreement_before = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        let sync_balance_before = match &agreement_before.role {
            ProviderRole::Replica { sync_balance, .. } => *sync_balance,
            _ => panic!("expected replica"),
        };

        assert_ok!(StorageProvider::top_up_replica_sync_balance(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            50
        ));

        let agreement_after = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        let sync_balance_after = match &agreement_after.role {
            ProviderRole::Replica { sync_balance, .. } => *sync_balance,
            _ => panic!("expected replica"),
        };
        assert_eq!(sync_balance_after, sync_balance_before + 50);
    });
}

#[test]
fn top_up_replica_sync_balance_fails_no_agreement() {
    new_test_ext().execute_with(|| {
        let bucket_id = create_bucket(1, 1);

        assert_noop!(
            StorageProvider::top_up_replica_sync_balance(
                RuntimeOrigin::signed(1),
                bucket_id,
                2,
                100
            ),
            Error::<Test>::AgreementNotFound
        );
    });
}

/// Helper: set up a bucket with a primary provider (3) holding a snapshot,
/// and a replica provider (2) with an accepted replica agreement.
fn setup_replica_with_snapshot() -> u64 {
    use sp_core::H256;
    use storage_primitives::Commitment;

    // Provider 3 = primary
    register_provider(3, 200);
    // Provider 2 = replica
    setup_provider_with_replicas(2, 200);

    // Create bucket with primary agreement on provider 3
    let bucket_id = setup_agreement(3, 1, 50, 200);

    // Insert a snapshot on the bucket (provider 3 signed)
    Buckets::<Test>::mutate(bucket_id, |maybe_bucket| {
        if let Some(bucket) = maybe_bucket {
            bucket.snapshot = Some(BucketSnapshot {
                commitment: Commitment {
                    mmr_root: H256::repeat_byte(0xAB),
                    start_seq: 0,
                    leaf_count: 10,
                },
                checkpoint_block: 1,
                primary_signers: bitvec::bitvec![u8, Lsb0; 1],
            });
        }
    });

    // Establish a replica agreement for provider 2 via provider-signed terms.
    setup_replica_agreement(
        2,
        1,
        bucket_id,
        50,
        200,
        ReplicaTerms {
            sync_balance: 500,
            min_sync_interval: 10,
            sync_price: 10,
        },
    );

    bucket_id
}

#[test]
fn confirm_replica_sync_happy_path() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_replica_with_snapshot();

        let provider_balance_before = Balances::free_balance(2);

        // Sync with current snapshot root at position 0
        let mut roots = [None; 7];
        roots[0] = Some(sp_core::H256::repeat_byte(0xAB));

        assert_ok!(StorageProvider::confirm_replica_sync(
            RuntimeOrigin::signed(2),
            bucket_id,
            roots,
            sign_sync_roots(2, bucket_id, &roots),
        ));

        // Provider should receive sync_price (10)
        assert_eq!(Balances::free_balance(2), provider_balance_before + 10);
        // ...and it counts as lifetime revenue.
        assert_eq!(
            Providers::<Test>::get(2).unwrap().stats.lifetime_revenue,
            10
        );

        // Sync balance should decrease
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        match &agreement.role {
            ProviderRole::Replica {
                sync_balance,
                last_sync,
                ..
            } => {
                assert_eq!(*sync_balance, 490); // 500 - 10
                assert!(last_sync.is_some());
                let record = last_sync.as_ref().unwrap();
                assert_eq!(record.commitment.mmr_root, sp_core::H256::repeat_byte(0xAB));
                assert_eq!(record.block, 1);
                // Synced to the current snapshot: its range is recorded.
                assert_eq!(record.commitment.start_seq, 0);
                assert_eq!(record.commitment.leaf_count, 10);
            }
            _ => panic!("expected replica"),
        }
    });
}

/// The roots attestation is actually verified: a zeroed signature (what a
/// non-attesting node used to submit) and a signature over different roots
/// are both rejected.
#[test]
fn confirm_replica_sync_rejects_bad_roots_signature() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_replica_with_snapshot();

        let mut roots = [None; 7];
        roots[0] = Some(sp_core::H256::repeat_byte(0xAB));

        // Zeroed signature.
        provider_signer(2);
        assert_noop!(
            StorageProvider::confirm_replica_sync(
                RuntimeOrigin::signed(2),
                bucket_id,
                roots,
                sp_runtime::MultiSignature::Sr25519([0u8; 64].into()),
            ),
            Error::<Test>::InvalidSignature
        );

        // Valid signature, but over a different roots array.
        let sig = sign_sync_roots(2, bucket_id, &[None; 7]);
        assert_noop!(
            StorageProvider::confirm_replica_sync(RuntimeOrigin::signed(2), bucket_id, roots, sig),
            Error::<Test>::InvalidSignature
        );

        // Valid signatures over the same roots, but for another bucket,
        // another agreement and another chain.
        use codec::Encode;
        use sp_core::Pair as _;
        use storage_primitives::{AgreementId, ReplicaSyncPayload};
        let agreement_id = agreement_id_of(2, bucket_id);
        let genesis_hash = StorageProvider::genesis_hash();
        for payload in [
            ReplicaSyncPayload::new(genesis_hash, bucket_id + 1, agreement_id, roots),
            ReplicaSyncPayload::new(
                genesis_hash,
                bucket_id,
                AgreementId(agreement_id.0 + 1),
                roots,
            ),
            ReplicaSyncPayload::new(H256::repeat_byte(0x01), bucket_id, agreement_id, roots),
        ] {
            let sig = provider_signer(2).sign(&payload.encode()).into();
            assert_noop!(
                StorageProvider::confirm_replica_sync(
                    RuntimeOrigin::signed(2),
                    bucket_id,
                    roots,
                    sig
                ),
                Error::<Test>::InvalidSignature
            );
        }
    });
}

#[test]
fn challenge_replica_binds_to_synced_range() {
    use sp_core::H256;
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_replica_with_snapshot();

        // Replica (provider 2) syncs to the current snapshot (start_seq 0, leaf_count 10).
        let mut roots = [None; 7];
        roots[0] = Some(H256::repeat_byte(0xAB));
        assert_ok!(StorageProvider::confirm_replica_sync(
            RuntimeOrigin::signed(2),
            bucket_id,
            roots,
            sign_sync_roots(2, bucket_id, &roots),
        ));

        // Anyone can challenge the replica; the challenge is bound to the synced range.
        assert_ok!(StorageProvider::challenge_replica(
            RuntimeOrigin::signed(4),
            bucket_id,
            2,
            storage_primitives::ChunkLocation {
                leaf_index: 3,
                chunk_index: 1,
            },
        ));

        assert_eq!(Challenges::<Test>::iter_prefix(101).count(), 1);
        let c = Challenges::<Test>::get(101, 0).unwrap();
        assert_eq!(c.provider, 2);
        assert_eq!(c.commitment.mmr_root, H256::repeat_byte(0xAB));
        assert_eq!(c.commitment.start_seq, 0);
        // Bound to the snapshot's real leaf_count, not a placeholder.
        assert_eq!(c.commitment.leaf_count, 10);
        assert_eq!(c.target.leaf_index, 3);
        assert_eq!(c.target.chunk_index, 1);
    });
}

#[test]
fn challenge_replica_binds_to_historical_sync_range() {
    use sp_core::H256;
    use storage_primitives::{ChunkLocation, Commitment};
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_replica_with_snapshot();

        // A historical entry distinct from the current snapshot, with its own range.
        let historical = Commitment {
            mmr_root: H256::repeat_byte(0x11),
            start_seq: 2,
            leaf_count: 5,
        };
        Buckets::<Test>::mutate(bucket_id, |bucket| {
            bucket.as_mut().unwrap().historical_roots[0] = (1, historical);
        });

        // The replica syncs to the historical root (position 1), not the snapshot.
        let mut roots = [None; 7];
        roots[1] = Some(historical.mmr_root);
        assert_ok!(StorageProvider::confirm_replica_sync(
            RuntimeOrigin::signed(2),
            bucket_id,
            roots,
            sign_sync_roots(2, bucket_id, &roots),
        ));
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        let ProviderRole::Replica { last_sync, .. } = &agreement.role else {
            panic!("expected replica");
        };
        assert_eq!(last_sync.as_ref().unwrap().commitment, historical);

        // A challenge binds to that range: its last leaf is in, the next is out.
        assert_noop!(
            StorageProvider::challenge_replica(
                RuntimeOrigin::signed(4),
                bucket_id,
                2,
                ChunkLocation {
                    leaf_index: 5,
                    chunk_index: 0,
                },
            ),
            Error::<Test>::LeafNotInCommitment
        );
        assert_ok!(StorageProvider::challenge_replica(
            RuntimeOrigin::signed(4),
            bucket_id,
            2,
            ChunkLocation {
                leaf_index: 4,
                chunk_index: 0,
            },
        ));
        assert_eq!(
            Challenges::<Test>::get(101, 0).unwrap().commitment,
            historical
        );
    });
}

#[test]
fn confirm_replica_sync_rejects_an_unwritten_historical_entry() {
    use sp_core::H256;
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_replica_with_snapshot();

        // No checkpoint has written position 1 yet; its zero root is not a
        // commitment, so claiming it must not earn a sync payment or a
        // last_sync the replica cannot be challenged on.
        let mut roots = [None; 7];
        roots[1] = Some(H256::zero());
        assert_noop!(
            StorageProvider::confirm_replica_sync(
                RuntimeOrigin::signed(2),
                bucket_id,
                roots,
                sign_sync_roots(2, bucket_id, &roots),
            ),
            Error::<Test>::InvalidSyncRoot
        );
    });
}

#[test]
fn confirm_replica_sync_fails_sync_too_frequent() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_replica_with_snapshot();

        // First sync
        let mut roots = [None; 7];
        roots[0] = Some(sp_core::H256::repeat_byte(0xAB));
        assert_ok!(StorageProvider::confirm_replica_sync(
            RuntimeOrigin::signed(2),
            bucket_id,
            roots,
            sign_sync_roots(2, bucket_id, &roots),
        ));

        // Move the snapshot forward so the sync is not rejected as a repeat.
        Buckets::<Test>::mutate(bucket_id, |maybe_bucket| {
            if let Some(bucket) = maybe_bucket {
                if let Some(snapshot) = &mut bucket.snapshot {
                    snapshot.commitment.mmr_root = sp_core::H256::repeat_byte(0xCD);
                    snapshot.commitment.leaf_count = 11;
                }
            }
        });

        // Try to sync again before min_sync_interval (10 blocks)
        run_to_block(5); // Only 4 blocks later, need at least 10

        let mut roots2 = [None; 7];
        roots2[0] = Some(sp_core::H256::repeat_byte(0xCD));
        assert_noop!(
            StorageProvider::confirm_replica_sync(
                RuntimeOrigin::signed(2),
                bucket_id,
                roots2,
                sign_sync_roots(2, bucket_id, &roots2),
            ),
            Error::<Test>::SyncTooFrequent
        );
    });
}

#[test]
fn confirm_replica_sync_fails_after_expiry() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_replica_with_snapshot();
        let expires_at = StorageAgreements::<Test>::get(bucket_id, 2)
            .unwrap()
            .expires_at;

        let mut roots = [None; 7];
        roots[0] = Some(sp_core::H256::repeat_byte(0xAB));

        // At `expires_at` the replica is no longer challengeable, so it is
        // not paid for a sync either.
        frame_system::Pallet::<Test>::set_block_number(expires_at);
        assert_noop!(
            StorageProvider::confirm_replica_sync(
                RuntimeOrigin::signed(2),
                bucket_id,
                roots,
                sign_sync_roots(2, bucket_id, &roots),
            ),
            Error::<Test>::AgreementExpired
        );

        // One block earlier the agreement is live and the sync is paid.
        frame_system::Pallet::<Test>::set_block_number(expires_at - 1);
        let balance_before = Balances::free_balance(2);
        assert_ok!(StorageProvider::confirm_replica_sync(
            RuntimeOrigin::signed(2),
            bucket_id,
            roots,
            sign_sync_roots(2, bucket_id, &roots),
        ));
        assert_eq!(Balances::free_balance(2), balance_before + 10);
    });
}

#[test]
fn confirm_replica_sync_fails_insufficient_balance() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);

        // Set up replica with very low sync_balance
        register_provider(3, 200);
        setup_provider_with_replicas(2, 200);
        let bucket_id = setup_agreement(3, 1, 50, 200);

        Buckets::<Test>::mutate(bucket_id, |maybe_bucket| {
            if let Some(bucket) = maybe_bucket {
                bucket.snapshot = Some(BucketSnapshot {
                    commitment: storage_primitives::Commitment {
                        mmr_root: sp_core::H256::repeat_byte(0xAB),
                        start_seq: 0,
                        leaf_count: 10,
                    },
                    checkpoint_block: 1,
                    primary_signers: bitvec::bitvec![u8, Lsb0; 1],
                });
            }
        });

        // Establish replica with sync_balance < sync_price
        setup_replica_agreement(
            2,
            1,
            bucket_id,
            50,
            200,
            ReplicaTerms {
                sync_balance: 5, // Less than sync_price (10)
                min_sync_interval: 10,
                sync_price: 10,
            },
        );

        let mut roots = [None; 7];
        roots[0] = Some(sp_core::H256::repeat_byte(0xAB));

        assert_noop!(
            StorageProvider::confirm_replica_sync(
                RuntimeOrigin::signed(2),
                bucket_id,
                roots,
                sign_sync_roots(2, bucket_id, &roots),
            ),
            Error::<Test>::InsufficientSyncBalance
        );
    });
}

#[test]
fn confirm_replica_sync_fails_invalid_root() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_replica_with_snapshot();

        // Provide a root that doesn't match snapshot or historical roots
        let mut roots = [None; 7];
        roots[0] = Some(sp_core::H256::repeat_byte(0xFF)); // Wrong root

        assert_noop!(
            StorageProvider::confirm_replica_sync(
                RuntimeOrigin::signed(2),
                bucket_id,
                roots,
                sign_sync_roots(2, bucket_id, &roots),
            ),
            Error::<Test>::InvalidSyncRoot
        );
    });
}

#[test]
fn confirm_replica_sync_fails_same_root() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_replica_with_snapshot();

        // First sync succeeds
        let mut roots = [None; 7];
        roots[0] = Some(sp_core::H256::repeat_byte(0xAB));
        assert_ok!(StorageProvider::confirm_replica_sync(
            RuntimeOrigin::signed(2),
            bucket_id,
            roots,
            sign_sync_roots(2, bucket_id, &roots),
        ));

        // Advance past min_sync_interval
        run_to_block(12);

        // Try to sync with same root — should fail
        assert_noop!(
            StorageProvider::confirm_replica_sync(
                RuntimeOrigin::signed(2),
                bucket_id,
                roots,
                sign_sync_roots(2, bucket_id, &roots),
            ),
            Error::<Test>::InvalidSyncRoot
        );
    });
}

#[test]
fn confirm_replica_sync_emits_event() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_replica_with_snapshot();

        let mut roots = [None; 7];
        roots[0] = Some(sp_core::H256::repeat_byte(0xAB));

        assert_ok!(StorageProvider::confirm_replica_sync(
            RuntimeOrigin::signed(2),
            bucket_id,
            roots,
            sign_sync_roots(2, bucket_id, &roots),
        ));

        let expected = RuntimeEvent::StorageProvider(crate::Event::ReplicaSynced {
            bucket_id,
            provider: 2,
            mmr_root: sp_core::H256::repeat_byte(0xAB),
            position_matched: 0,
            sync_payment: 10,
        });
        assert!(frame_system::Pallet::<Test>::events()
            .iter()
            .any(|r| r.event == expected));
    });
}

#[test]
fn confirm_replica_sync_after_interval_with_newer_commitment() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_replica_with_snapshot();

        // First sync
        let mut roots = [None; 7];
        roots[0] = Some(sp_core::H256::repeat_byte(0xAB));
        assert_ok!(StorageProvider::confirm_replica_sync(
            RuntimeOrigin::signed(2),
            bucket_id,
            roots,
            sign_sync_roots(2, bucket_id, &roots),
        ));

        // Update snapshot root
        Buckets::<Test>::mutate(bucket_id, |maybe_bucket| {
            if let Some(bucket) = maybe_bucket {
                if let Some(snapshot) = &mut bucket.snapshot {
                    snapshot.commitment.mmr_root = sp_core::H256::repeat_byte(0xCD);
                    snapshot.commitment.leaf_count = 11;
                }
            }
        });

        // Advance past min_sync_interval (10)
        run_to_block(12);

        // The second sync succeeds because the commitment is newer.
        let mut roots2 = [None; 7];
        roots2[0] = Some(sp_core::H256::repeat_byte(0xCD));
        assert_ok!(StorageProvider::confirm_replica_sync(
            RuntimeOrigin::signed(2),
            bucket_id,
            roots2,
            sign_sync_roots(2, bucket_id, &roots2),
        ));

        // Verify last_sync updated
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        match &agreement.role {
            ProviderRole::Replica {
                sync_balance,
                last_sync,
                ..
            } => {
                assert_eq!(*sync_balance, 480); // 500 - 10 - 10
                let record = last_sync.as_ref().unwrap();
                assert_eq!(record.commitment.mmr_root, sp_core::H256::repeat_byte(0xCD));
                assert_eq!(record.block, 12);
            }
            _ => panic!("expected replica"),
        }
    });
}

/// A replica is liable for exactly the root it confirmed, so a newer
/// canonical root does not answer a `challenge_replica` challenge.
#[test]
fn replica_cannot_answer_with_superseded() {
    use sp_core::H256;
    use storage_primitives::ChunkLocation;
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_replica_with_snapshot();

        // Replica 2 confirms the current root 0xAB (0..10).
        let mut roots = [None; 7];
        roots[0] = Some(H256::repeat_byte(0xAB));
        assert_ok!(StorageProvider::confirm_replica_sync(
            RuntimeOrigin::signed(2),
            bucket_id,
            roots,
            sign_sync_roots(2, bucket_id, &roots),
        ));

        let target = ChunkLocation {
            leaf_index: 3,
            chunk_index: 0,
        };
        // (101, 0): the replica, bound to its confirmed root 0xAB.
        assert_ok!(StorageProvider::challenge_replica(
            RuntimeOrigin::signed(4),
            bucket_id,
            2,
            target,
        ));
        assert_eq!(
            Challenges::<Test>::get(101, 0).unwrap().kind,
            ChallengeKind::Replica
        );

        // A new checkpoint replaces 0xAB with 0xCD and covers the leaf.
        super::challenge::advance_snapshot_root(bucket_id);

        // The challenge stays open.
        assert_noop!(
            StorageProvider::respond_to_challenge(
                RuntimeOrigin::signed(2),
                ChallengeId {
                    deadline: 101,
                    index: 0,
                },
                ChallengeResponse::<Test>::Superseded,
            ),
            Error::<Test>::InvalidSupersededClaim
        );
        assert!(Challenges::<Test>::get(101, 0).is_some());
    });
}

/// The kind of a challenge decides the valid responses, not the provider's
/// role. A replica that signed an off-chain commitment answers a challenge on
/// it with `Superseded`, as a primary does.
#[test]
fn offchain_challenge_against_a_replica_accepts_superseded() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_replica_with_snapshot();

        assert_ok!(super::challenge::challenge_offchain_past_snapshot(
            4, bucket_id, 2
        ));
        assert_eq!(
            Challenges::<Test>::get(101, 0).unwrap().kind,
            ChallengeKind::Offchain
        );

        super::challenge::advance_snapshot_root(bucket_id);
        assert_ok!(StorageProvider::respond_to_challenge(
            RuntimeOrigin::signed(2),
            ChallengeId {
                deadline: 101,
                index: 0,
            },
            ChallengeResponse::<Test>::Superseded,
        ));
    });
}

/// An off-chain challenge against a replica also accepts an admin-signed
/// `Deleted`.
#[test]
fn offchain_challenge_against_a_replica_accepts_deleted() {
    use sp_core::H256;
    use storage_primitives::Commitment;
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_replica_with_snapshot();
        // Signatures verify against a registered key, so the admin (account 1)
        // registers one.
        register_provider(1, 200);

        // The challenge is on seq 10.
        assert_ok!(super::challenge::challenge_offchain_past_snapshot(
            4, bucket_id, 2
        ));

        // The admin signs a deletion of every seq below 11.
        let deletion = Commitment {
            mmr_root: H256::repeat_byte(0x77),
            start_seq: 11,
            leaf_count: 0,
        };
        assert_ok!(StorageProvider::respond_to_challenge(
            RuntimeOrigin::signed(2),
            ChallengeId {
                deadline: 101,
                index: 0,
            },
            ChallengeResponse::<Test>::Deleted {
                new_mmr_root: deletion.mmr_root,
                new_start_seq: deletion.start_seq,
                admin: 1,
                admin_signature: sign_commitment_under(
                    1,
                    bucket_id,
                    agreement_id_of(2, bucket_id),
                    deletion,
                ),
            },
        ));
    });
}

/// The snapshot rule of `challenge_offchain` does not depend on the provider's
/// role: a leaf that the snapshot covers is rejected for a replica too.
#[test]
fn challenge_offchain_rejects_a_covered_leaf_for_a_replica() {
    use storage_primitives::ChunkLocation;
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_replica_with_snapshot();

        // The snapshot covers seq 0..10. The replica signed a commitment over
        // seq 0..11, and its leaf 3 is in the snapshot's range.
        let commitment = Commitment {
            mmr_root: H256::repeat_byte(0xEE),
            start_seq: 0,
            leaf_count: 11,
        };
        assert_noop!(
            StorageProvider::challenge_offchain(
                RuntimeOrigin::signed(4),
                bucket_id,
                2,
                agreement_id_of(2, bucket_id),
                commitment,
                ChunkLocation {
                    leaf_index: 3,
                    chunk_index: 0,
                },
                sign_commitment_by(2, bucket_id, commitment),
            ),
            Error::<Test>::LeafInSnapshot
        );
    });
}

/// `Deleted` is not valid for a `challenge_replica` challenge: the same
/// admin-signed deletion that answers the primary's challenge is rejected for
/// the replica's.
#[test]
fn replica_cannot_answer_with_deleted() {
    use sp_core::H256;
    use storage_primitives::{ChunkLocation, Commitment};
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        let bucket_id = setup_replica_with_snapshot();
        // Signatures verify against a registered key, so the admin (account 1)
        // registers one.
        register_provider(1, 200);

        let mut roots = [None; 7];
        roots[0] = Some(H256::repeat_byte(0xAB));
        assert_ok!(StorageProvider::confirm_replica_sync(
            RuntimeOrigin::signed(2),
            bucket_id,
            roots,
            sign_sync_roots(2, bucket_id, &roots),
        ));

        let target = ChunkLocation {
            leaf_index: 3,
            chunk_index: 0,
        };
        assert_ok!(StorageProvider::challenge_replica(
            RuntimeOrigin::signed(4),
            bucket_id,
            2,
            target,
        ));
        assert_ok!(StorageProvider::challenge_checkpoint(
            RuntimeOrigin::signed(4),
            bucket_id,
            3,
            target,
        ));

        // The admin signs a deletion of seq 0..4, which covers the challenged
        // seq 3.
        let deletion = Commitment {
            mmr_root: H256::repeat_byte(0x77),
            start_seq: 4,
            leaf_count: 0,
        };
        let deleted_under = |agreement_id| ChallengeResponse::<Test>::Deleted {
            new_mmr_root: deletion.mmr_root,
            new_start_seq: deletion.start_seq,
            admin: 1,
            admin_signature: sign_commitment_under(1, bucket_id, agreement_id, deletion),
        };
        let deleted = || deleted_under(agreement_id_of(3, bucket_id));

        // A deletion the admin signed for another agreement of the bucket
        // does not answer a challenge of the primary's agreement.
        let for_other_agreement = deleted_under(agreement_id_of(2, bucket_id));
        assert_noop!(
            StorageProvider::respond_to_challenge(
                RuntimeOrigin::signed(3),
                ChallengeId {
                    deadline: 101,
                    index: 1,
                },
                for_other_agreement,
            ),
            Error::<Test>::InvalidDeletionClaim
        );
        assert_ok!(StorageProvider::respond_to_challenge(
            RuntimeOrigin::signed(3),
            ChallengeId {
                deadline: 101,
                index: 1,
            },
            deleted(),
        ));
        assert_noop!(
            StorageProvider::respond_to_challenge(
                RuntimeOrigin::signed(2),
                ChallengeId {
                    deadline: 101,
                    index: 0,
                },
                deleted(),
            ),
            Error::<Test>::InvalidDeletionClaim
        );
        assert!(Challenges::<Test>::get(101, 0).is_some());
    });
}

#[test]
fn add_replica_provider_fails_when_below_min_agreement_bytes() {
    new_test_ext().execute_with(|| {
        register_provider_with_settings(
            2,
            200,
            ProviderSettings {
                accepting_primary: true,
                replica_sync_price: Some(10),
                min_agreement_bytes: 51,
                ..Default::default()
            },
        );
        let bucket_id = create_bucket(1, 1);

        let (terms, sig) = signed_replica_terms(
            2,
            1,
            bucket_id,
            50,
            100,
            ReplicaTerms {
                sync_balance: 100,
                min_sync_interval: 10,
                sync_price: 10,
            },
        );
        assert_err!(
            StorageProvider::add_replica_provider(
                RuntimeOrigin::signed(1),
                bucket_id,
                2,
                terms,
                sig
            ),
            Error::<Test>::MaxBytesBelowMinimum
        );
    });
}

/// Two checkpoints at anchor blocks 3 and 4: the second replaces the
/// snapshot but not `historical_roots[0]`, which keeps the first commitment.
/// Returns `(bucket_id, older, current)`.
fn bucket_with_an_older_historical_root() -> (u64, Commitment, Commitment) {
    let (bucket_id, older, current) = bucket_with_two_checkpoints(3, 4);
    let bucket = Buckets::<Test>::get(bucket_id).unwrap();
    assert_eq!(bucket.snapshot.unwrap().commitment, current);
    assert_eq!(bucket.historical_roots[0].1, older);
    (bucket_id, older, current)
}

/// A bucket with checkpoints at anchor blocks `first_block` and
/// `second_block`, and a replica agreement for provider 2. Returns
/// `(bucket_id, first, second)`.
fn bucket_with_two_checkpoints(
    first_block: u64,
    second_block: u64,
) -> (u64, Commitment, Commitment) {
    register_provider(3, 200);
    setup_provider_with_replicas(2, 200);
    let bucket_id = setup_agreement(3, 1, 50, 200);
    let first = Commitment {
        mmr_root: H256::repeat_byte(0x01),
        start_seq: 0,
        leaf_count: 5,
    };
    let second = Commitment {
        mmr_root: H256::repeat_byte(0x02),
        start_seq: 0,
        leaf_count: 10,
    };
    System::set_block_number(first_block);
    assert_ok!(StorageProvider::checkpoint(
        RuntimeOrigin::signed(1),
        bucket_id,
        first,
        sign_commitment(bucket_id, first, &[3]),
    ));
    System::set_block_number(second_block);
    assert_ok!(StorageProvider::checkpoint(
        RuntimeOrigin::signed(1),
        bucket_id,
        second,
        sign_commitment(bucket_id, second, &[3]),
    ));
    setup_replica_agreement(
        2,
        1,
        bucket_id,
        50,
        200,
        ReplicaTerms {
            sync_balance: 500,
            min_sync_interval: 10,
            sync_price: 10,
        },
    );
    (bucket_id, first, second)
}

fn replica_sync_balance(bucket_id: u64, provider: u64) -> u64 {
    match StorageAgreements::<Test>::get(bucket_id, provider)
        .unwrap()
        .role
    {
        ProviderRole::Replica { sync_balance, .. } => sync_balance,
        ProviderRole::Primary => panic!("expected replica"),
    }
}

#[test]
fn confirm_replica_sync_rejects_an_older_root_after_a_newer_one() {
    new_test_ext().execute_with(|| {
        let (bucket_id, older, current) = bucket_with_an_older_historical_root();

        let mut roots = [None; 7];
        roots[0] = Some(current.mmr_root);
        assert_ok!(StorageProvider::confirm_replica_sync(
            RuntimeOrigin::signed(2),
            bucket_id,
            roots,
            sign_sync_roots(2, bucket_id, &roots),
        ));
        assert_eq!(replica_sync_balance(bucket_id, 2), 490);

        // The older root is still matchable at position 1 but is not a new
        // state for this replica, so it is not paid again.
        run_to_block(14);
        let mut roots = [None; 7];
        roots[1] = Some(older.mmr_root);
        assert_noop!(
            StorageProvider::confirm_replica_sync(
                RuntimeOrigin::signed(2),
                bucket_id,
                roots,
                sign_sync_roots(2, bucket_id, &roots),
            ),
            Error::<Test>::InvalidSyncRoot
        );
        assert_eq!(replica_sync_balance(bucket_id, 2), 490);
    });
}

#[test]
fn confirm_replica_sync_pays_a_lagging_replica_for_each_step_forward() {
    new_test_ext().execute_with(|| {
        let (bucket_id, older, current) = bucket_with_an_older_historical_root();

        // A replica behind the tip confirms the older historical root first.
        let mut roots = [None; 7];
        roots[1] = Some(older.mmr_root);
        assert_ok!(StorageProvider::confirm_replica_sync(
            RuntimeOrigin::signed(2),
            bucket_id,
            roots,
            sign_sync_roots(2, bucket_id, &roots),
        ));
        assert_eq!(replica_sync_balance(bucket_id, 2), 490);

        // Catching up with the current snapshot is paid once more.
        run_to_block(14);
        let mut roots = [None; 7];
        roots[0] = Some(current.mmr_root);
        assert_ok!(StorageProvider::confirm_replica_sync(
            RuntimeOrigin::signed(2),
            bucket_id,
            roots,
            sign_sync_roots(2, bucket_id, &roots),
        ));
        assert_eq!(replica_sync_balance(bucket_id, 2), 480);
    });
}

#[test]
fn confirm_replica_sync_pays_for_a_deletion_that_keeps_the_end() {
    new_test_ext().execute_with(|| {
        let (bucket_id, _older, current) = bucket_with_an_older_historical_root();

        let mut roots = [None; 7];
        roots[0] = Some(current.mmr_root);
        assert_ok!(StorageProvider::confirm_replica_sync(
            RuntimeOrigin::signed(2),
            bucket_id,
            roots,
            sign_sync_roots(2, bucket_id, &roots),
        ));
        assert_eq!(replica_sync_balance(bucket_id, 2), 490);

        // A deletion checkpoint: the start moves to 5, the end stays at 10.
        let deleted = Commitment {
            mmr_root: H256::repeat_byte(0x03),
            start_seq: 5,
            leaf_count: 5,
        };
        run_to_block(14);
        assert_ok!(StorageProvider::checkpoint(
            RuntimeOrigin::signed(1),
            bucket_id,
            deleted,
            sign_commitment(bucket_id, deleted, &[3]),
        ));

        let mut roots = [None; 7];
        roots[0] = Some(deleted.mmr_root);
        assert_ok!(StorageProvider::confirm_replica_sync(
            RuntimeOrigin::signed(2),
            bucket_id,
            roots,
            sign_sync_roots(2, bucket_id, &roots),
        ));
        assert_eq!(replica_sync_balance(bucket_id, 2), 480);
    });
}

/// With several roots submitted, an older match in an earlier position does
/// not hide a newer match in a later one.
#[test]
fn confirm_replica_sync_skips_an_older_match_for_a_newer_one() {
    new_test_ext().execute_with(|| {
        // Checkpoints at anchor blocks 6 and 7: position 1 (prime 3) keeps
        // the first commitment, position 2 (prime 7) gets the second.
        let (bucket_id, older, newer) = bucket_with_two_checkpoints(6, 7);
        let bucket = Buckets::<Test>::get(bucket_id).unwrap();
        assert_eq!(bucket.historical_roots[0].1, older);
        assert_eq!(bucket.historical_roots[1].1, newer);

        let mut roots = [None; 7];
        roots[1] = Some(older.mmr_root);
        assert_ok!(StorageProvider::confirm_replica_sync(
            RuntimeOrigin::signed(2),
            bucket_id,
            roots,
            sign_sync_roots(2, bucket_id, &roots),
        ));
        assert_eq!(replica_sync_balance(bucket_id, 2), 490);

        run_to_block(17);
        let mut roots = [None; 7];
        roots[1] = Some(older.mmr_root);
        roots[2] = Some(newer.mmr_root);
        assert_ok!(StorageProvider::confirm_replica_sync(
            RuntimeOrigin::signed(2),
            bucket_id,
            roots,
            sign_sync_roots(2, bucket_id, &roots),
        ));
        assert_eq!(replica_sync_balance(bucket_id, 2), 480);
        System::assert_has_event(RuntimeEvent::StorageProvider(crate::Event::ReplicaSynced {
            bucket_id,
            provider: 2,
            mmr_root: newer.mmr_root,
            position_matched: 2,
            sync_payment: 10,
        }));
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        assert!(matches!(
            agreement.role,
            ProviderRole::Replica { last_sync: Some(record), .. } if record.commitment == newer
        ));
    });
}

/// No submitted root is newer than the last sync: the snapshot match and the
/// historical match are both skipped.
#[test]
fn confirm_replica_sync_rejects_when_no_root_is_newer() {
    new_test_ext().execute_with(|| {
        let (bucket_id, older, current) = bucket_with_an_older_historical_root();

        let mut roots = [None; 7];
        roots[0] = Some(current.mmr_root);
        assert_ok!(StorageProvider::confirm_replica_sync(
            RuntimeOrigin::signed(2),
            bucket_id,
            roots,
            sign_sync_roots(2, bucket_id, &roots),
        ));

        run_to_block(14);
        let mut roots = [None; 7];
        roots[0] = Some(current.mmr_root);
        roots[1] = Some(older.mmr_root);
        assert_noop!(
            StorageProvider::confirm_replica_sync(
                RuntimeOrigin::signed(2),
                bucket_id,
                roots,
                sign_sync_roots(2, bucket_id, &roots),
            ),
            Error::<Test>::InvalidSyncRoot
        );
    });
}
