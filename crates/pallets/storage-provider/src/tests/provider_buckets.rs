// SPDX-License-Identifier: Apache-2.0

//! `ProviderBuckets` has one entry for each agreement, and the
//! `provider_buckets` runtime API pages it. Source: the design's "Reverse
//! indexes & client reads" section.

use super::*;
use storage_primitives::EndAction;

fn indexed(provider: u64) -> Vec<u64> {
    let mut buckets: Vec<u64> = ProviderBuckets::<Test>::iter_key_prefix(provider).collect();
    buckets.sort();
    buckets
}

/// Bucket ids of every page of `query_provider_buckets`, `limit` ids per
/// page.
fn all_provider_buckets_by_cursor(provider: u64, limit: u32) -> Vec<u64> {
    let mut buckets = Vec::new();
    let mut start_after = None;
    loop {
        let page = StorageProvider::query_provider_buckets(&provider, start_after, limit);
        let full = page.len() == limit as usize;
        buckets.extend(page.iter().copied());
        match page.last() {
            Some(last) if full => start_after = Some(*last),
            _ => return buckets,
        }
    }
}

#[test]
fn index_has_an_entry_for_a_primary_and_a_replica_agreement() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        register_provider(3, 200);
        let bucket_id = setup_agreement(2, 1, 10, 100);
        assert_eq!(indexed(2), vec![bucket_id]);
        assert!(indexed(3).is_empty());

        setup_added_primary(3, 1, bucket_id, 10, 100);

        assert_eq!(indexed(2), vec![bucket_id]);
        assert_eq!(indexed(3), vec![bucket_id]);
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn end_agreement_removes_only_its_own_index_entry() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let first = setup_agreement(2, 1, 10, 100);
        let second = setup_agreement(2, 4, 10, 100);
        assert_eq!(indexed(2).len(), 2);

        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(1),
            first,
            2,
            EndAction::Pay
        ));

        assert_eq!(indexed(2), vec![second]);
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn claim_expired_agreement_removes_the_index_entry() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        let bucket_id = setup_agreement(2, 1, 10, 100);
        let agreement = StorageAgreements::<Test>::get(bucket_id, 2).unwrap();
        run_to_block(agreement.expires_at + 51);

        assert_ok!(StorageProvider::claim_expired_agreement(
            RuntimeOrigin::signed(2),
            bucket_id
        ));

        assert!(indexed(2).is_empty());
        assert_ok!(StorageProvider::do_try_state());
    });
}

#[test]
fn query_provider_buckets_pages_return_each_bucket_once_in_agreement_order() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        for client in 1..=7 {
            setup_agreement(2, client, 10, 100);
        }
        // The order before the index existed: `StorageAgreements` key order.
        let expected: Vec<u64> = StorageAgreements::<Test>::iter()
            .filter(|(_, provider, _)| *provider == 2)
            .map(|(bucket_id, _, _)| bucket_id)
            .collect();
        assert_eq!(expected.len(), 7);

        // Pages of 3 end with a short page; pages of 7 end with a full page
        // followed by an empty one.
        assert_eq!(all_provider_buckets_by_cursor(2, 3), expected);
        assert_eq!(all_provider_buckets_by_cursor(2, 7), expected);
    });
}

#[test]
fn query_provider_buckets_continues_after_the_cursor_agreement_ended() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        for client in 1..=6 {
            setup_agreement(2, client, 10, 100);
        }
        let order = StorageProvider::query_provider_buckets(&2, None, 100);
        let cursor = order[1];
        let admin = Buckets::<Test>::get(cursor).unwrap().creator;
        assert_ok!(StorageProvider::end_agreement(
            RuntimeOrigin::signed(admin),
            cursor,
            2,
            EndAction::Pay
        ));

        assert_eq!(
            StorageProvider::query_provider_buckets(&2, Some(cursor), 100),
            order[2..].to_vec()
        );
    });
}

#[test]
fn query_provider_buckets_lists_only_the_requested_provider() {
    new_test_ext().execute_with(|| {
        register_provider(2, 200);
        register_provider(3, 200);
        let shared = setup_agreement(2, 1, 10, 100);
        setup_added_primary(3, 1, shared, 10, 100);
        let only_3 = setup_agreement(3, 4, 10, 100);

        assert_eq!(all_provider_buckets_by_cursor(2, 1), vec![shared]);
        let mut of_3 = all_provider_buckets_by_cursor(3, 1);
        of_3.sort();
        let mut expected = vec![shared, only_3];
        expected.sort();
        assert_eq!(of_3, expected);
        assert!(StorageProvider::query_provider_buckets(&99, None, 10).is_empty());
    });
}

#[test]
fn query_provider_buckets_limit_is_clamped_to_the_page_maximum() {
    new_test_ext().execute_with(|| {
        let max = crate::runtime_api::MAX_PROVIDER_BUCKETS_PAGE as u64;
        for id in 1000..1000 + max + 44 {
            ProviderBuckets::<Test>::insert(2, id, ());
        }

        assert_eq!(
            StorageProvider::query_provider_buckets(&2, None, u32::MAX).len(),
            max as usize
        );
        assert_eq!(
            StorageProvider::query_provider_buckets(&2, None, max as u32 + 1).len(),
            max as usize
        );
        assert_eq!(
            all_provider_buckets_by_cursor(2, 100).len(),
            max as usize + 44
        );
    });
}
