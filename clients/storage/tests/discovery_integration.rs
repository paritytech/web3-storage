// SPDX-License-Identifier: Apache-2.0

//! Integration tests for `DiscoveryClient`.
//!
//! All tests are read-only (no extrinsics submitted). They use `chain_setup`
//! to ensure at least one provider (Alice) is registered before querying.
//!
//! Requires a running parachain at `ws://127.0.0.1:2222`:
//!
//! ```bash
//! just start-chain
//! cargo test --test discovery_integration -- --nocapture
//! ```
//!
//! Tests are skipped (not failed) when the chain is unreachable.

use client_test_support::{chain_guard, chain_setup, dev_discovery};
use storage_client::discovery::IneligibleReason;
use storage_client::StorageRequirements;

// ─── list_providers ───────────────────────────────────────────────────────────

/// After `chain_setup` registers Alice, `list_providers` returns at least one entry.
#[tokio::test]
async fn test_list_providers() {
    let _guard = chain_guard().await;

    let setup = match chain_setup().await {
        Some(s) => s,
        None => {
            eprintln!("Chain not reachable — skipping test_list_providers");
            return;
        }
    };

    let discovery = dev_discovery()
        .await
        .expect("chain was already reachable in chain_setup");

    let providers = discovery
        .list_providers(None, 100)
        .await
        .expect("list_providers should not error");

    assert!(
        !providers.is_empty(),
        "at least Alice should be registered after chain_setup"
    );

    let accounts: Vec<&str> = providers.iter().map(|(a, _)| a.as_str()).collect();
    assert!(
        accounts.contains(&setup.alice_ss58.as_str()),
        "Alice ({}) should appear in list_providers, got {:?}",
        setup.alice_ss58,
        accounts
    );

    for (account, info) in &providers {
        assert!(!account.is_empty(), "account should not be empty");
        println!(
            "  provider={} stake={} capacity={} price={} accepting={}",
            account, info.stake, info.max_capacity, info.price_per_byte, info.accepting_primary
        );
    }
}

/// Both pages have at most 1 item; page1 differs from page0 when ≥ 2 providers exist.
#[tokio::test]
async fn test_list_providers_pagination() {
    let _guard = chain_guard().await;

    let _setup = match chain_setup().await {
        Some(s) => s,
        None => {
            eprintln!("Chain not reachable — skipping test_list_providers_pagination");
            return;
        }
    };

    let discovery = dev_discovery()
        .await
        .expect("chain was already reachable in chain_setup");

    let page0 = discovery
        .list_providers(None, 1)
        .await
        .expect("list_providers page 0");
    let cursor = page0.last().map(|(account, _)| account.clone());
    let page1 = discovery
        .list_providers(cursor.as_deref(), 1)
        .await
        .expect("list_providers page 1");

    assert!(page0.len() <= 1, "page0 should have at most 1 item");
    assert!(page1.len() <= 1, "page1 should have at most 1 item");

    if page0.len() == 1 && page1.len() == 1 {
        assert_ne!(
            page0[0].0, page1[0].0,
            "page0 and page1 should return different providers when there are ≥ 2"
        );
    }

    // Walking the whole list one provider per page, by cursor, returns the
    // same providers in the same order as a single page.
    let whole: Vec<String> = discovery
        .list_providers(None, 100)
        .await
        .expect("list_providers whole")
        .into_iter()
        .map(|(account, _)| account)
        .collect();
    let mut walked: Vec<String> = Vec::new();
    loop {
        let cursor = walked.last().cloned();
        let page = discovery
            .list_providers(cursor.as_deref(), 1)
            .await
            .expect("list_providers walk");
        match page.into_iter().next() {
            Some((account, _)) => walked.push(account),
            None => break,
        }
    }
    assert_eq!(walked, whole);

    println!("page0 len={}, page1 len={}", page0.len(), page1.len());
}

// ─── get_provider_info ────────────────────────────────────────────────────────

/// Returns `Some` for Alice (registered by chain_setup) and `None` for unknown.
#[tokio::test]
async fn test_get_provider_info() {
    let _guard = chain_guard().await;

    let setup = match chain_setup().await {
        Some(s) => s,
        None => {
            eprintln!("Chain not reachable — skipping test_get_provider_info");
            return;
        }
    };

    let discovery = dev_discovery()
        .await
        .expect("chain was already reachable in chain_setup");

    let info = discovery
        .get_provider_info(&setup.alice_ss58)
        .await
        .expect("get_provider_info should not error")
        .expect("Alice should be found after chain_setup");

    assert!(info.accepting_primary, "Alice should be accepting primary");
    assert!(info.stake > 0, "Alice's stake should be > 0");

    println!(
        "get_provider_info OK: account={} stake={} accepting={}",
        setup.alice_ss58, info.stake, info.accepting_primary
    );

    // Zero account — must return None.
    let unknown = "5C4hrfjw9DjXZTzV3MwzrrAr9P1MJhSrvWGWqi1eSuyUpnhM";
    let none_result = discovery
        .get_provider_info(unknown)
        .await
        .expect("get_provider_info for unknown should not error");

    assert!(none_result.is_none(), "unknown account should return None");
}

// ─── can_provider_accept ──────────────────────────────────────────────────────

/// Alice is accepting after chain_setup:
///   - `can_provider_accept(alice, 0)` → true
///   - `can_provider_accept(alice, capacity + 1)` → false
#[tokio::test]
async fn test_can_provider_accept() {
    let _guard = chain_guard().await;

    let setup = match chain_setup().await {
        Some(s) => s,
        None => {
            eprintln!("Chain not reachable — skipping test_can_provider_accept");
            return;
        }
    };

    let discovery = dev_discovery()
        .await
        .expect("chain was already reachable in chain_setup");

    let can_accept_zero = discovery
        .can_provider_accept(&setup.alice_ss58, 0)
        .await
        .expect("can_provider_accept should not error");

    assert!(
        can_accept_zero,
        "Alice should accept 0 bytes after chain_setup"
    );

    // chain_setup registers Alice with 10 GiB capacity.
    let over_capacity = 10u64 * 1024 * 1024 * 1024 + 1;
    let can_accept_over = discovery
        .can_provider_accept(&setup.alice_ss58, over_capacity)
        .await
        .expect("can_provider_accept should not error");

    assert!(
        !can_accept_over,
        "Alice should not accept {over_capacity} bytes (over 10 GiB capacity)"
    );

    println!(
        "can_provider_accept(0)={can_accept_zero}, can_provider_accept({over_capacity})={can_accept_over}"
    );
}

// ─── providers_with_capacity ─────────────────────────────────────────────────

/// `providers_with_capacity(0)` includes Alice; `providers_with_capacity(u64::MAX)` excludes all.
#[tokio::test]
async fn test_providers_with_capacity() {
    let _guard = chain_guard().await;

    let setup = match chain_setup().await {
        Some(s) => s,
        None => {
            eprintln!("Chain not reachable — skipping test_providers_with_capacity");
            return;
        }
    };

    let discovery = dev_discovery()
        .await
        .expect("chain was already reachable in chain_setup");

    let all_accepting = discovery
        .providers_with_capacity(0, 0, 100)
        .await
        .expect("providers_with_capacity(0) should not error");

    let accounts: Vec<&str> = all_accepting.iter().map(|(a, _)| a.as_str()).collect();
    assert!(
        accounts.contains(&setup.alice_ss58.as_str()),
        "Alice should appear in providers_with_capacity(0)"
    );

    for (account, info) in &all_accepting {
        assert!(
            info.accepting_primary || info.replica_sync_price.is_some(),
            "provider {account} is not accepting any agreement kind"
        );
    }

    let none_match = discovery
        .providers_with_capacity(u64::MAX, 0, 100)
        .await
        .expect("providers_with_capacity(u64::MAX) should not error");

    assert!(
        none_match.is_empty(),
        "no provider should match u64::MAX bytes"
    );

    println!(
        "providers_with_capacity(0)={} providers_with_capacity(u64::MAX)={}",
        all_accepting.len(),
        none_match.len()
    );
}

// ─── find_providers ───────────────────────────────────────────────────────────

/// Results list eligible providers first, then price ascending, and Alice
/// appears with loose requirements.
#[tokio::test]
async fn test_find_providers_ranked() {
    let _guard = chain_guard().await;

    let setup = match chain_setup().await {
        Some(s) => s,
        None => {
            eprintln!("Chain not reachable — skipping test_find_providers_ranked");
            return;
        }
    };

    let discovery = dev_discovery()
        .await
        .expect("chain was already reachable in chain_setup");

    let requirements = StorageRequirements {
        bytes_needed: 0,
        min_duration: 0,
        max_price_per_byte: u128::MAX,
        primary_only: true,
    };

    let matched = discovery
        .find_providers(requirements, 100)
        .await
        .expect("find_providers should not error");

    let accounts: Vec<&str> = matched.iter().map(|m| m.account.as_str()).collect();
    assert!(
        accounts.contains(&setup.alice_ss58.as_str()),
        "Alice should be in find_providers results"
    );

    let keys: Vec<(bool, u128)> = matched
        .iter()
        .map(|m| (!m.ineligible_reasons.is_empty(), m.info.price_per_byte))
        .collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(
        keys, sorted,
        "find_providers results must list eligible providers first, then price ascending"
    );

    println!("find_providers returned {} provider(s)", matched.len());
    for m in &matched {
        println!(
            "  account={} ineligible={:?} price={}",
            m.account, m.ineligible_reasons, m.info.price_per_byte
        );
    }
}

/// Alice charges a non-zero price_per_byte (set in chain_setup), so with
/// `max_price_per_byte = 0` she is returned with `PriceTooHigh`.
#[tokio::test]
async fn test_find_providers_flags_price_too_high() {
    let _guard = chain_guard().await;

    let setup = match chain_setup().await {
        Some(s) => s,
        None => {
            eprintln!("Chain not reachable — skipping test_find_providers_flags_price_too_high");
            return;
        }
    };

    let discovery = dev_discovery()
        .await
        .expect("chain was already reachable in chain_setup");

    let requirements = StorageRequirements {
        bytes_needed: 0,
        min_duration: 0,
        max_price_per_byte: 0,
        primary_only: true,
    };

    let matched = discovery
        .find_providers(requirements.clone(), 100)
        .await
        .expect("find_providers with price=0 should not error");

    let alice = matched
        .iter()
        .find(|m| m.account == setup.alice_ss58)
        .expect("Alice is over budget but must still be returned");

    assert!(
        alice.info.price_per_byte > 0,
        "Alice's price should exceed the zero ceiling this test requests"
    );
    assert!(
        alice
            .ineligible_reasons
            .contains(&IneligibleReason::PriceTooHigh),
        "an over-budget provider must report PriceTooHigh, got {:?}",
        alice.ineligible_reasons
    );

    let best = discovery
        .find_best_provider(requirements)
        .await
        .expect("find_best_provider should not error");
    assert!(
        best.as_ref().is_none_or(|b| b.account != setup.alice_ss58),
        "find_best_provider must not return an over-budget provider"
    );

    println!("matched providers: {}", matched.len());
}

/// With requirements inside Alice's settings (duration 1..=1_000_000, set in
/// chain_setup) `find_best_provider` returns an eligible provider.
#[tokio::test]
async fn test_find_best_provider_returns_eligible() {
    let _guard = chain_guard().await;

    let _setup = match chain_setup().await {
        Some(s) => s,
        None => {
            eprintln!("Chain not reachable — skipping test_find_best_provider_returns_eligible");
            return;
        }
    };

    let discovery = dev_discovery()
        .await
        .expect("chain was already reachable in chain_setup");

    let best = discovery
        .find_best_provider(StorageRequirements {
            bytes_needed: 0,
            min_duration: 100,
            max_price_per_byte: u128::MAX,
            primary_only: true,
        })
        .await
        .expect("find_best_provider should not error")
        .expect("Alice is eligible, so a best provider exists");

    assert!(
        best.is_eligible(),
        "find_best_provider returned an ineligible provider: {:?}",
        best.ineligible_reasons
    );
}
