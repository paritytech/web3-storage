// SPDX-License-Identifier: Apache-2.0

use super::*;
use codec::Encode;
use sp_core::H256;
use storage_primitives::{ChunkLocation, Commitment, ReplicaTerms};

#[test]
fn query_provider_info_returns_data() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);

        let info = StorageProvider::query_provider_info(&2);
        assert!(info.is_some());
        let info = info.unwrap();
        assert_eq!(info.stake, 200);
        assert_eq!(info.committed_bytes, 0);
        assert!(info.accepting_primary);
    });
}

#[test]
fn query_provider_info_none_for_unknown() {
    new_test_ext().execute_with(|| {
        let info = StorageProvider::query_provider_info(&99);
        assert!(info.is_none());
    });
}

#[test]
fn query_bucket_info_returns_data() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);

        // Insert snapshot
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

        let response = StorageProvider::query_bucket_info(bucket_id);
        assert!(response.is_some());
        let response = response.unwrap();
        assert_eq!(response.bucket_id, bucket_id);
        assert_eq!(response.min_providers, 1);
        assert_eq!(response.member_count, 1);
        assert_eq!(response.admin_count, 1);
        assert!(response.snapshot.is_some());
        let snapshot = response.snapshot.unwrap();
        assert_eq!(snapshot.commitment.mmr_root, H256::repeat_byte(0xAB));
        assert_eq!(snapshot.commitment.leaf_count, 10);

        // Primary providers should include provider 2
        assert!(!response.primary_providers.is_empty());
        assert!(response.primary_providers.contains(&2u64.encode()));
    });
}

#[test]
fn query_bucket_info_none_for_unknown() {
    new_test_ext().execute_with(|| {
        let response = StorageProvider::query_bucket_info(999);
        assert!(response.is_none());
    });
}

#[test]
fn query_agreement_info_returns_data() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);

        let response = StorageProvider::query_agreement_info(bucket_id, &2);
        assert!(response.is_some());
        let response = response.unwrap();
        assert_eq!(response.agreement_id, agreement_id_of(2, bucket_id));
        assert_eq!(response.max_bytes, 50);
        assert_eq!(response.owner, 1u64.encode());
        assert_eq!(response.provider, 2u64.encode());
        assert!(!response.extensions_blocked);
        assert!(matches!(response.role, ProviderRole::Primary));
    });
}

#[test]
fn query_agreement_info_none_for_unknown() {
    new_test_ext().execute_with(|| {
        let response = StorageProvider::query_agreement_info(999, &2);
        assert!(response.is_none());
    });
}

#[test]
fn query_bucket_agreements_returns_data() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        register_provider(4, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);
        setup_added_primary(4, 1, bucket_id, 30, 200);

        let agreements = StorageProvider::query_bucket_agreements(bucket_id);
        assert_eq!(agreements.len(), 2);
        assert!(agreements.iter().all(|a| a.bucket_id == bucket_id));
        assert!(agreements.iter().any(|a| a.provider == 2u64.encode()));
        assert!(agreements.iter().any(|a| a.provider == 4u64.encode()));
    });
}

#[test]
fn query_bucket_agreements_empty_for_unknown() {
    new_test_ext().execute_with(|| {
        let agreements = StorageProvider::query_bucket_agreements(999);
        assert!(agreements.is_empty());
    });
}

#[test]
fn query_provider_agreements_returns_data() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_a = setup_agreement(2, 1, 50, 200);
        let bucket_b = setup_agreement(2, 3, 50, 200);

        let agreements = StorageProvider::query_provider_agreements(&2, None, 10);
        assert_eq!(agreements.len(), 2);
        assert!(agreements.iter().all(|a| a.provider == 2u64.encode()));
        assert!(agreements.iter().any(|a| a.bucket_id == bucket_a));
        assert!(agreements.iter().any(|a| a.bucket_id == bucket_b));
    });
}

/// Every page of `query_claimable_agreements` for `provider`, with `limit`
/// agreements read per page.
fn all_claimable(provider: u64, limit: u32) -> Vec<u64> {
    let mut claimable = Vec::new();
    let mut start_after = None;
    loop {
        let (page, next) =
            StorageProvider::query_claimable_agreements(&provider, start_after, limit);
        claimable.extend(page);
        match next {
            Some(bucket_id) => start_after = Some(bucket_id),
            None => return claimable,
        }
    }
}

#[test]
fn query_claimable_agreements_lists_only_what_the_claim_accepts() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let short = setup_agreement(2, 1, 50, 100);
        let long = setup_agreement(2, 3, 50, 200);
        let expires_at = StorageAgreements::<Test>::get(short, 2).unwrap().expires_at;

        // SettlementTimeout is 50. At the last block of the window nothing is
        // claimable.
        run_to_block(expires_at + 50);
        assert!(all_claimable(2, 10).is_empty());

        run_to_block(expires_at + 51);
        assert_eq!(all_claimable(2, 10), vec![short]);
        assert!(all_claimable(99, 10).is_empty());

        // With one agreement per page, the page of the agreement that is
        // not claimable is empty and returns the cursor of the next page.
        let (first, second_cursor) = StorageProvider::query_claimable_agreements(&2, None, 1);
        let (second, third_cursor) =
            StorageProvider::query_claimable_agreements(&2, second_cursor, 1);
        assert!(second_cursor.is_some() && third_cursor.is_some());
        let mut pages = [first, second];
        pages.sort();
        assert_eq!(pages, [vec![], vec![short]]);
        assert_eq!(
            StorageProvider::query_claimable_agreements(&2, third_cursor, 1),
            (vec![], None)
        );

        // The extrinsic rejects the bucket that the query does not list.
        assert_noop!(
            StorageProvider::claim_expired_agreement(RuntimeOrigin::signed(2), long, 2),
            Error::<Test>::AgreementNotExpired
        );

        assert_ok!(StorageProvider::claim_expired_agreement(
            RuntimeOrigin::signed(2),
            short,
            2
        ));
        assert!(all_claimable(2, 10).is_empty());
    });
}

#[test]
fn query_claimable_agreements_pages_cover_every_agreement_once() {
    new_test_ext().execute_with(|| {
        register_provider(2, 500);
        register_provider(4, 500);
        let mut expected: Vec<u64> = (0..5).map(|_| setup_agreement(2, 1, 10, 100)).collect();
        // Another provider's agreement is in the same map and not in the pages.
        setup_agreement(4, 1, 10, 100);
        let expires_at = StorageAgreements::<Test>::get(expected[0], 2)
            .unwrap()
            .expires_at;
        run_to_block(expires_at + 60);
        expected.sort();

        for limit in [1, 2, 5, 10] {
            let mut claimable = all_claimable(2, limit);
            claimable.sort();
            assert_eq!(claimable, expected, "limit {limit}");
        }

        // A page reads at most `limit` agreements and returns the cursor of the next page.
        let (page, next) = StorageProvider::query_claimable_agreements(&2, None, 2);
        assert_eq!(page.len(), 2);
        assert_eq!(next, page.last().copied());

        // A claim between two pages removes the cursor's agreement. The next
        // page still starts after it.
        assert_ok!(StorageProvider::claim_expired_agreement(
            RuntimeOrigin::signed(2),
            page[1],
            2
        ));
        let (rest, _) = StorageProvider::query_claimable_agreements(&2, next, 10);
        assert_eq!(rest.len(), 3);
        assert!(!rest.contains(&page[0]) && !rest.contains(&page[1]));

        // A limit of 0 reads one agreement.
        assert_eq!(
            StorageProvider::query_claimable_agreements(&2, None, 0)
                .0
                .len(),
            1
        );
    });
}

#[test]
fn query_claimable_agreements_clamps_the_limit() {
    new_test_ext().execute_with(|| {
        use crate::runtime_api::MAX_CLAIMABLE_AGREEMENTS_PAGE;

        register_provider(2, 200);
        let bucket = setup_agreement(2, 1, 10, 100);
        let agreement = StorageAgreements::<Test>::get(bucket, 2).unwrap();
        // The query reads only the agreement records, so copies under other
        // bucket ids are enough: one more than the largest page.
        for extra in 0..u64::from(MAX_CLAIMABLE_AGREEMENTS_PAGE) {
            StorageAgreements::<Test>::insert(1_000 + extra, 2, agreement.clone());
        }
        run_to_block(agreement.expires_at + 51);

        let (page, next) = StorageProvider::query_claimable_agreements(&2, None, u32::MAX);
        assert_eq!(page.len() as u32, MAX_CLAIMABLE_AGREEMENTS_PAGE);
        assert!(next.is_some());
        assert_eq!(
            all_claimable(2, u32::MAX).len() as u32,
            MAX_CLAIMABLE_AGREEMENTS_PAGE + 1
        );
    });
}

#[test]
fn query_claimable_agreements_pages_a_bucket_with_several_providers() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let shared = setup_agreement(2, 1, 10, 100);
        let other = setup_agreement(2, 1, 10, 100);
        let agreement = StorageAgreements::<Test>::get(shared, 2).unwrap();
        // Two more providers have an agreement on the bucket of the cursor.
        StorageAgreements::<Test>::insert(shared, 4, agreement.clone());
        StorageAgreements::<Test>::insert(shared, 5, agreement.clone());
        run_to_block(agreement.expires_at + 51);

        let mut claimable = all_claimable(2, 1);
        claimable.sort();
        assert_eq!(claimable, vec![shared, other]);
        assert_eq!(all_claimable(4, 1), vec![shared]);
        assert_eq!(all_claimable(5, 1), vec![shared]);
    });
}

#[test]
fn query_provider_agreements_empty_for_unknown() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        setup_agreement(2, 1, 50, 200);

        let agreements = StorageProvider::query_provider_agreements(&99, None, 10);
        assert!(agreements.is_empty());
    });
}

#[test]
fn ensure_can_commit_bytes_checks_capacity() {
    new_test_ext().execute_with(|| {
        register_provider_with_settings(
            2,
            200,
            ProviderSettings {
                accepting_primary: true,
                max_capacity: 100,
                ..Default::default()
            },
        );
        let provider = Providers::<Test>::get(2).unwrap();

        assert_eq!(
            StorageProvider::ensure_can_commit_bytes(&provider, 50),
            Ok(50)
        );
        assert_eq!(
            StorageProvider::ensure_can_commit_bytes(&provider, 100),
            Ok(100)
        );
        assert_eq!(
            StorageProvider::ensure_can_commit_bytes(&provider, 101),
            Err(Error::<Test>::CapacityExceeded.into())
        );
    });
}

#[test]
fn ensure_can_commit_bytes_unlimited_capacity_checks_stake() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let provider = Providers::<Test>::get(2).unwrap();

        assert_eq!(
            StorageProvider::ensure_can_commit_bytes(&provider, 200),
            Ok(200)
        );
        assert_eq!(
            StorageProvider::ensure_can_commit_bytes(&provider, 201),
            Err(Error::<Test>::InsufficientStakeForBytes.into())
        );
    });
}

#[test]
fn ensure_can_commit_bytes_rejects_a_sum_that_overflows() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        setup_agreement(2, 1, 50, 100);

        let provider = Providers::<Test>::get(2).unwrap();
        assert_eq!(
            StorageProvider::ensure_can_commit_bytes(&provider, u64::MAX),
            Err(Error::<Test>::ArithmeticOverflow.into())
        );
    });
}

#[test]
fn ensure_can_commit_bytes_rejects_zero_bytes_for_a_provider_above_capacity() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        setup_agreement(2, 1, 50, 100);
        let provider = Providers::<Test>::get(2).unwrap();
        assert_eq!(
            StorageProvider::ensure_can_commit_bytes(&provider, 0),
            Ok(50)
        );

        Providers::<Test>::mutate(2, |provider| {
            provider.as_mut().unwrap().settings.max_capacity = 40;
        });

        let provider = Providers::<Test>::get(2).unwrap();
        assert_eq!(
            StorageProvider::ensure_can_commit_bytes(&provider, 0),
            Err(Error::<Test>::CapacityExceeded.into())
        );
    });
}

#[test]
fn query_bucket_providers_returns_list() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);

        let providers = StorageProvider::query_bucket_providers(bucket_id);
        assert_eq!(providers, vec![2]);
    });
}

#[test]
fn query_bucket_providers_includes_replicas() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        register_provider_with_settings(
            3,
            200,
            ProviderSettings {
                accepting_primary: true,
                replica_sync_price: Some(10),
                ..Default::default()
            },
        );
        let bucket_id = setup_agreement(2, 1, 50, 200);
        setup_replica_agreement(
            3,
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

        let mut providers = StorageProvider::query_bucket_providers(bucket_id);
        providers.sort();
        assert_eq!(providers, vec![2, 3]);
    });
}

#[test]
fn query_bucket_providers_empty_for_unknown_bucket() {
    new_test_ext().execute_with(|| {
        assert!(StorageProvider::query_bucket_providers(99).is_empty());
    });
}

#[test]
fn query_challenges_at_returns_data() {
    new_test_ext().execute_with(|| {
        frame_system::Pallet::<Test>::set_block_number(1);
        register_provider(2, 200);
        register_provider(4, 200);
        let bucket_id = setup_agreement(2, 1, 50, 200);
        setup_added_primary(4, 1, bucket_id, 50, 200);

        // Insert snapshot signed by both primaries (bits 0 and 1).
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

        // Two challenges at the same deadline: index 0 -> provider 2,
        // index 1 -> provider 4.
        assert_ok!(StorageProvider::challenge_checkpoint(
            RuntimeOrigin::signed(3),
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
            4,
            ChunkLocation {
                leaf_index: 0,
                chunk_index: 0,
            },
        ));

        // `iter_prefix` order is hash-dependent, so look entries up by their
        // stable `index` rather than position.
        let challenges = StorageProvider::query_challenges_at(101);
        assert_eq!(challenges.len(), 2);
        let find = |idx: u16| {
            challenges
                .iter()
                .find(|c| c.index == idx)
                .unwrap_or_else(|| panic!("challenge index {idx} present"))
        };

        let c0 = find(0);
        assert_eq!(c0.bucket_id, bucket_id);
        assert_eq!(c0.provider, 2u64.encode());
        assert_eq!(c0.challenger, 3u64.encode());
        assert_eq!(c0.deadline, 101);
        assert_eq!(c0.deposit, 100);

        let c1 = find(1);
        assert_eq!(c1.provider, 4u64.encode());
        assert_eq!(c1.challenger, 5u64.encode());
        assert_eq!(c1.deadline, 101);

        // Resolve sibling index 0: its challenger cancels it.
        assert_ok!(StorageProvider::cancel_challenge(
            RuntimeOrigin::signed(3),
            ChallengeId {
                deadline: 101,
                index: 0,
            },
        ));

        // After removing sibling index 0, the survivor is still reported at its
        // original index 1.
        let remaining = StorageProvider::query_challenges_at(101);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].index, 1);
        assert_eq!(remaining[0].provider, 4u64.encode());
    });
}

/// Helper: set up a bucket with two primaries (2 and 4), a snapshot signed by
/// both, and one open challenge per primary (challenger 3 -> provider 2,
/// challenger 5 -> provider 4). Returns the bucket_id.
fn setup_two_challenges() -> u64 {
    frame_system::Pallet::<Test>::set_block_number(1);
    register_provider(2, 200);
    register_provider(4, 200);
    let bucket_id = setup_agreement(2, 1, 50, 200);
    setup_added_primary(4, 1, bucket_id, 50, 200);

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

    assert_ok!(StorageProvider::challenge_checkpoint(
        RuntimeOrigin::signed(3),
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
        4,
        ChunkLocation {
            leaf_index: 0,
            chunk_index: 0,
        },
    ));

    bucket_id
}

#[test]
fn query_bucket_challenges_returns_data() {
    new_test_ext().execute_with(|| {
        let bucket_id = setup_two_challenges();

        let challenges = StorageProvider::query_bucket_challenges(bucket_id);
        assert_eq!(challenges.len(), 2);
        assert!(challenges.iter().all(|c| c.bucket_id == bucket_id));
        assert!(challenges.iter().any(|c| c.provider == 2u64.encode()));
        assert!(challenges.iter().any(|c| c.provider == 4u64.encode()));
    });
}

#[test]
fn query_bucket_challenges_empty_for_unknown() {
    new_test_ext().execute_with(|| {
        setup_two_challenges();

        let challenges = StorageProvider::query_bucket_challenges(999);
        assert!(challenges.is_empty());
    });
}

#[test]
fn query_provider_challenges_returns_data() {
    new_test_ext().execute_with(|| {
        let bucket_id = setup_two_challenges();

        let challenges = StorageProvider::query_provider_challenges(&2);
        assert_eq!(challenges.len(), 1);
        assert_eq!(challenges[0].bucket_id, bucket_id);
        assert_eq!(challenges[0].provider, 2u64.encode());
        assert_eq!(challenges[0].challenger, 3u64.encode());
    });
}

/// The provider responder acts on this list, so an expired challenge (which
/// `respond_to_challenge` rejects) must drop out of it the block after its
/// deadline.
#[test]
fn query_provider_challenges_omits_expired() {
    new_test_ext().execute_with(|| {
        setup_two_challenges();
        let deadline = u64::from(StorageProvider::query_provider_challenges(&2)[0].deadline);

        System::set_block_number(deadline);
        assert_eq!(StorageProvider::query_provider_challenges(&2).len(), 1);

        System::set_block_number(deadline + 1);
        assert!(StorageProvider::query_provider_challenges(&2).is_empty());
        assert_eq!(StorageProvider::query_challenger_challenges(&3).len(), 1);
    });
}

#[test]
fn query_provider_challenges_empty_for_unknown() {
    new_test_ext().execute_with(|| {
        setup_two_challenges();

        let challenges = StorageProvider::query_provider_challenges(&99);
        assert!(challenges.is_empty());
    });
}

#[test]
fn query_challenger_challenges_returns_data() {
    new_test_ext().execute_with(|| {
        let bucket_id = setup_two_challenges();

        let challenges = StorageProvider::query_challenger_challenges(&5);
        assert_eq!(challenges.len(), 1);
        assert_eq!(challenges[0].bucket_id, bucket_id);
        assert_eq!(challenges[0].provider, 4u64.encode());
        assert_eq!(challenges[0].challenger, 5u64.encode());
    });
}

#[test]
fn query_challenger_challenges_empty_for_unknown() {
    new_test_ext().execute_with(|| {
        setup_two_challenges();

        let challenges = StorageProvider::query_challenger_challenges(&99);
        assert!(challenges.is_empty());
    });
}

#[test]
fn reputation_score_matches_client_cases() {
    let stats = |defended: u32, failed: u32| ProviderStats::<Test> {
        challenges_received_public: defended,
        challenges_failed: failed,
        ..Default::default()
    };
    // No resolved challenges yet: benefit of the doubt.
    assert_eq!(stats(0, 0).reputation(), 100);
    // Every challenge defended.
    assert_eq!(stats(10, 0).reputation(), 100);
    // Half failed.
    assert_eq!(stats(5, 5).reputation(), 50);
    // All failed.
    assert_eq!(stats(0, 10).reputation(), 0);
    // Mostly failed: floor of the defended share.
    assert_eq!(stats(3, 9).reputation(), 25);
}

#[test]
fn query_provider_info_reports_lifetime_revenue() {
    new_test_ext().execute_with(|| {
        register_provider_with_settings(
            2,
            200,
            ProviderSettings {
                price_per_byte: 1,
                accepting_primary: true,
                ..Default::default()
            },
        );
        assert_eq!(
            StorageProvider::query_provider_info(&2)
                .unwrap()
                .stats
                .lifetime_revenue,
            0
        );

        let bucket_id = setup_agreement(2, 1, 10, 100); // payment = 1 * 10 * 100 = 1000
        run_to_block(101);
        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            storage_primitives::EndAction::Pay
        ));

        let revenue = Providers::<Test>::get(2).unwrap().stats.lifetime_revenue;
        assert_eq!(revenue, 1000, "sanity check on the underlying storage");
        assert_eq!(
            StorageProvider::query_provider_info(&2)
                .unwrap()
                .stats
                .lifetime_revenue,
            revenue as u128,
        );
    });
}

#[test]
fn query_providers_reports_lifetime_revenue() {
    new_test_ext().execute_with(|| {
        register_provider_with_settings(
            2,
            200,
            ProviderSettings {
                price_per_byte: 1,
                accepting_primary: true,
                ..Default::default()
            },
        );
        let bucket_id = setup_agreement(2, 1, 10, 100);
        run_to_block(101);
        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            bucket_id,
            2,
            storage_primitives::EndAction::Pay
        ));

        let listed = StorageProvider::query_providers(None, 10);
        assert_eq!(listed.len(), 1);
        assert_eq!(
            listed[0].1.stats.lifetime_revenue,
            Providers::<Test>::get(2).unwrap().stats.lifetime_revenue as u128,
        );
    });
}

/// Every page of `query_providers`, `limit` providers per page.
fn all_providers_by_cursor(limit: u32) -> Vec<u64> {
    let mut accounts = Vec::new();
    let mut start_after = None;
    loop {
        let page = StorageProvider::query_providers(start_after, limit);
        let full = page.len() == limit as usize;
        accounts.extend(page.iter().map(|(account, _)| *account));
        match page.last() {
            Some((last, _)) if full => start_after = Some(*last),
            _ => return accounts,
        }
    }
}

/// Every page of `query_bucket_ids`, `limit` ids per page.
fn all_bucket_ids_by_cursor(limit: u32) -> Vec<u64> {
    let mut ids = Vec::new();
    let mut start_after = None;
    loop {
        let page = StorageProvider::query_bucket_ids(start_after, limit);
        let full = page.len() == limit as usize;
        ids.extend(page.iter().copied());
        match page.last() {
            Some(last) if full => start_after = Some(*last),
            _ => return ids,
        }
    }
}

#[test]
fn query_providers_pages_return_each_provider_once() {
    new_test_ext().execute_with(|| {
        for account in 1..=7 {
            register_provider(account, 200);
        }
        let mut expected: Vec<u64> = Providers::<Test>::iter_keys().collect();
        assert_eq!(expected.len(), 7);

        // 7 providers in pages of 3 end with a short page; pages of 7 end
        // with a full page followed by an empty one.
        assert_eq!(all_providers_by_cursor(3), expected);
        assert_eq!(all_providers_by_cursor(7), expected);

        expected.truncate(2);
        let first: Vec<u64> = StorageProvider::query_providers(None, 2)
            .into_iter()
            .map(|(account, _)| account)
            .collect();
        assert_eq!(first, expected);
    });
}

#[test]
fn query_providers_continues_after_the_cursor_provider_is_removed() {
    new_test_ext().execute_with(|| {
        for account in 1..=6 {
            register_provider(account, 200);
        }
        let order: Vec<u64> = Providers::<Test>::iter_keys().collect();
        let page = StorageProvider::query_providers(None, 2);
        let cursor = page.last().unwrap().0;
        assert_eq!(cursor, order[1]);

        Providers::<Test>::remove(cursor);

        let next: Vec<u64> = StorageProvider::query_providers(Some(cursor), 10)
            .into_iter()
            .map(|(account, _)| account)
            .collect();
        assert_eq!(next, order[2..].to_vec());
    });
}

#[test]
fn query_providers_limit_is_clamped_to_the_page_maximum() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let info = Providers::<Test>::get(2).unwrap();
        let max = crate::runtime_api::MAX_PROVIDERS_PAGE as u64;
        for account in 100..100 + max + 44 {
            Providers::<Test>::insert(account, info.clone());
        }

        assert_eq!(
            StorageProvider::query_providers(None, u32::MAX).len(),
            max as usize
        );
        assert_eq!(
            StorageProvider::query_providers(None, max as u32 + 1).len(),
            max as usize
        );
        // The entries past the first page are reachable by cursor.
        assert_eq!(all_providers_by_cursor(u32::MAX).len(), max as usize);
        assert_eq!(all_providers_by_cursor(100).len(), max as usize + 45);
    });
}

#[test]
fn query_bucket_ids_pages_return_each_bucket_once() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        for client in 1..=7 {
            setup_agreement(2, client, 10, 100);
        }
        let expected: Vec<u64> = Buckets::<Test>::iter_keys().collect();
        assert_eq!(expected.len(), 7);

        assert_eq!(all_bucket_ids_by_cursor(3), expected);
        assert_eq!(all_bucket_ids_by_cursor(7), expected);
    });
}

#[test]
fn query_bucket_ids_continues_after_the_cursor_bucket_is_removed() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        for client in 1..=6 {
            setup_agreement(2, client, 10, 100);
        }
        let order: Vec<u64> = Buckets::<Test>::iter_keys().collect();
        let cursor = StorageProvider::query_bucket_ids(None, 2)[1];
        assert_eq!(cursor, order[1]);

        Buckets::<Test>::remove(cursor);

        assert_eq!(
            StorageProvider::query_bucket_ids(Some(cursor), 10),
            order[2..].to_vec()
        );
    });
}

#[test]
fn query_bucket_ids_limit_is_clamped_to_the_page_maximum() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 10, 100);
        let bucket = Buckets::<Test>::get(bucket_id).unwrap();
        let max = crate::runtime_api::MAX_BUCKET_IDS_PAGE as u64;
        for id in 1000..1000 + max + 44 {
            Buckets::<Test>::insert(id, bucket.clone());
        }

        assert_eq!(
            StorageProvider::query_bucket_ids(None, u32::MAX).len(),
            max as usize
        );
        assert_eq!(
            StorageProvider::query_bucket_ids(None, max as u32 + 1).len(),
            max as usize
        );
        assert_eq!(all_bucket_ids_by_cursor(100).len(), max as usize + 45);
    });
}

/// Bucket ids of every page of `query_provider_agreements`, `limit`
/// agreements per page.
fn all_provider_agreements_by_cursor(provider: u64, limit: u32) -> Vec<u64> {
    let mut buckets = Vec::new();
    let mut start_after = None;
    loop {
        let page = StorageProvider::query_provider_agreements(&provider, start_after, limit);
        let full = page.len() == limit as usize;
        buckets.extend(page.iter().map(|a| a.bucket_id));
        match page.last() {
            Some(last) if full => start_after = Some(last.bucket_id),
            _ => return buckets,
        }
    }
}

#[test]
fn query_provider_agreements_pages_return_each_agreement_once() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        for client in 1..=7 {
            setup_agreement(2, client, 10, 100);
        }
        let expected: Vec<u64> = StorageAgreements::<Test>::iter()
            .filter(|(_, provider, _)| *provider == 2)
            .map(|(bucket_id, _, _)| bucket_id)
            .collect();
        assert_eq!(expected.len(), 7);

        // 7 agreements in pages of 3 end with a short page; pages of 7 end
        // with a full page followed by an empty one.
        assert_eq!(all_provider_agreements_by_cursor(2, 3), expected);
        assert_eq!(all_provider_agreements_by_cursor(2, 7), expected);
    });
}

#[test]
fn query_provider_agreements_continues_after_the_cursor_agreement_is_removed() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        for client in 1..=6 {
            setup_agreement(2, client, 10, 100);
        }
        let order: Vec<u64> = StorageAgreements::<Test>::iter()
            .map(|(bucket_id, _, _)| bucket_id)
            .collect();
        let cursor = StorageProvider::query_provider_agreements(&2, None, 2)[1].bucket_id;
        assert_eq!(cursor, order[1]);

        StorageAgreements::<Test>::remove(cursor, 2);

        let next: Vec<u64> = StorageProvider::query_provider_agreements(&2, Some(cursor), 10)
            .into_iter()
            .map(|a| a.bucket_id)
            .collect();
        assert_eq!(next, order[2..].to_vec());
    });
}

#[test]
fn query_provider_agreements_limit_is_clamped_to_the_page_maximum() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 10, 100);
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        let max = crate::runtime_api::MAX_PROVIDER_AGREEMENTS_PAGE as u64;
        for id in 1000..1000 + max + 44 {
            StorageAgreements::<Test>::insert(id, 2, agreement.clone());
        }

        assert_eq!(
            StorageProvider::query_provider_agreements(&2, None, u32::MAX).len(),
            max as usize
        );
        assert_eq!(
            StorageProvider::query_provider_agreements(&2, None, max as u32 + 1).len(),
            max as usize
        );
        assert_eq!(
            all_provider_agreements_by_cursor(2, 100).len(),
            max as usize + 45
        );
    });
}

#[test]
fn query_provider_agreements_skips_other_providers_in_the_same_bucket() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        register_provider(3, 200);
        let bucket_id = setup_agreement(2, 1, 10, 100);
        setup_added_primary(3, 1, bucket_id, 10, 100);
        let other = setup_agreement(3, 4, 10, 100);

        for provider in [2u64, 3] {
            let page = StorageProvider::query_provider_agreements(&provider, None, 10);
            assert!(page.iter().all(|a| a.provider == provider.encode()));
        }
        // Provider 3 holds two agreements, provider 2 holds one; a cursor on
        // the shared bucket leaves no agreement of provider 3 out or repeated.
        let mut buckets_of_3 = all_provider_agreements_by_cursor(3, 1);
        buckets_of_3.sort();
        let mut expected = vec![bucket_id, other];
        expected.sort();
        assert_eq!(buckets_of_3, expected);
        assert_eq!(all_provider_agreements_by_cursor(2, 1), vec![bucket_id]);
    });
}

#[test]
fn bucket_members_pages_through_every_member_once() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);
        for who in 2u64..=8 {
            assert_ok!(StorageProvider::set_member(
                RuntimeOrigin::signed(1),
                0,
                who,
                Role::Writer
            ));
        }

        let mut seen = Vec::new();
        let mut cursor = None;
        loop {
            let page = StorageProvider::query_bucket_members(0, cursor, 3);
            assert!(page.len() <= 3);
            let Some((last, _)) = page.last().cloned() else {
                break;
            };
            seen.extend(page.iter().map(|(account, _)| *account));
            cursor = Some(last);
        }

        seen.sort();
        assert_eq!(seen, (1u64..=8).collect::<Vec<_>>());
    });
}

#[test]
fn bucket_members_returns_roles_and_respects_limit() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);
        assert_ok!(StorageProvider::set_member(
            RuntimeOrigin::signed(1),
            0,
            2,
            Role::Reader
        ));

        let all = StorageProvider::query_bucket_members(0, None, 10);
        assert_eq!(all.len(), 2);
        assert!(all.contains(&(1, Role::Admin)));
        assert!(all.contains(&(2, Role::Reader)));
        assert_eq!(StorageProvider::query_bucket_members(0, None, 1).len(), 1);
        assert!(StorageProvider::query_bucket_members(0, None, 0).is_empty());
        assert!(StorageProvider::query_bucket_members(7, None, 10).is_empty());
    });
}

/// A page that starts after an account without a `BucketMembers` entry
/// contains the members whose storage key is greater than that account's key.
#[test]
fn bucket_members_starts_after_a_cursor_that_is_not_a_member() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);
        for who in 2u64..=8 {
            assert_ok!(StorageProvider::set_member(
                RuntimeOrigin::signed(1),
                0,
                who,
                Role::Writer
            ));
        }
        let key = |who: u64| BucketMembers::<Test>::hashed_key_for(0, who);
        let accounts = |page: Vec<(u64, Role)>| -> Vec<u64> {
            page.into_iter().map(|(account, _)| account).collect()
        };

        let all = accounts(StorageProvider::query_bucket_members(0, None, 100));

        // An account without an entry, with a key between member keys.
        let cursor = (100u64..)
            .find(|who| key(all[0]) < key(*who) && key(*who) < key(all[7]))
            .unwrap();
        let expected: Vec<_> = all
            .iter()
            .copied()
            .filter(|account| key(*account) > key(cursor))
            .collect();
        assert_eq!(
            accounts(StorageProvider::query_bucket_members(0, Some(cursor), 100)),
            expected
        );
    });
}

/// A page contains only members of the requested bucket, also when it reaches
/// the last member of that bucket.
#[test]
fn bucket_members_does_not_return_members_of_another_bucket() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);
        create_bucket(1, 1);
        for (bucket_id, who) in [(0, 2u64), (0, 3), (1, 10), (1, 11), (1, 12)] {
            assert_ok!(StorageProvider::set_member(
                RuntimeOrigin::signed(1),
                bucket_id,
                who,
                Role::Reader
            ));
        }

        for (bucket_id, members) in [(0, vec![1u64, 2, 3]), (1, vec![1, 10, 11, 12])] {
            let page = StorageProvider::query_bucket_members(bucket_id, None, 100);
            let mut accounts: Vec<_> = page.iter().map(|(account, _)| *account).collect();
            accounts.sort();
            assert_eq!(accounts, members);

            let last = page.last().map(|(account, _)| *account);
            assert!(StorageProvider::query_bucket_members(bucket_id, last, 100).is_empty());
        }
    });
}

/// A page has exactly `limit` members while more remain, so a page with fewer
/// is the last one, for any `limit`.
#[test]
fn bucket_members_returns_limit_members_while_more_remain() {
    new_test_ext().execute_with(|| {
        create_bucket(1, 1);
        // More members than the mock's `MaxMembers`: written directly.
        let member = BucketMembers::<Test>::get(0, 1).unwrap();
        for who in 0..299 {
            BucketMembers::<Test>::insert(0, 1_000 + who, member.clone());
        }

        assert_eq!(
            StorageProvider::query_bucket_members(0, None, 299).len(),
            299
        );
        assert_eq!(
            StorageProvider::query_bucket_members(0, None, 300).len(),
            300
        );
        assert_eq!(
            StorageProvider::query_bucket_members(0, None, u32::MAX).len(),
            300
        );
    });
}
