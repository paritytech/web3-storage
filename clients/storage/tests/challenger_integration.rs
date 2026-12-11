// SPDX-License-Identifier: Apache-2.0

//! Integration tests for `ChallengerClient`.
//!
//! Requires a running parachain at `ws://127.0.0.1:2222`:
//!
//! ```bash
//! just start-chain
//! cargo test --test challenger_integration -- --nocapture
//! ```
//!
//! Tests are skipped (not failed) when the chain is unreachable.

use client_test_support::{alice_challenger, chain_guard, chain_setup};

// ─── Read-only — no extrinsics submitted ──────────────────────────────────────

/// `list_my_challenges` should succeed and return a (possibly empty) list
/// even when Alice has submitted no challenges yet.
#[tokio::test]
async fn test_list_my_challenges_empty() {
    let _guard = chain_guard().await;

    let challenger = match alice_challenger().await {
        Some(c) => c,
        None => {
            eprintln!("Chain not reachable — skipping test_list_my_challenges_empty");
            return;
        }
    };

    let challenges = challenger
        .list_my_challenges()
        .await
        .expect("list_my_challenges should not error");

    println!("Alice has {} challenge(s) on-chain", challenges.len());

    for c in &challenges {
        assert!(!c.provider.is_empty(), "provider field should not be empty");
        println!(
            "  deadline={} index={} bucket={} provider={}",
            c.challenge_id.deadline, c.challenge_id.index, c.bucket_id, c.provider
        );
    }
}

// ─── Tests that require a registered provider (chain_setup) ───────────────────

/// `analyze_provider` works for a registered provider even when the bucket has
/// no checkpoint snapshot — returns valid (possibly zero) stats.
#[tokio::test]
async fn test_analyze_provider() {
    let _guard = chain_guard().await;

    let setup = match chain_setup().await {
        Some(s) => s,
        None => {
            eprintln!("Chain not reachable — skipping test_analyze_provider");
            return;
        }
    };

    let challenger = alice_challenger()
        .await
        .expect("chain was already reachable in chain_setup");

    // Alice is the registered provider (set up by chain_setup).
    let analysis = challenger
        .analyze_provider(setup.bucket_id, setup.alice_ss58.clone())
        .await
        .expect("analyze_provider should succeed for a registered provider");

    println!(
        "Provider analysis: reputation={} checkpoint_age={} success_rate={:.2} recommendation={:?}",
        analysis.reputation,
        analysis.last_checkpoint_age,
        analysis.challenge_success_rate,
        analysis.recommendation
    );

    assert!(analysis.reputation <= 100, "reputation should be 0-100");
    assert!(
        (0.0..=100.0).contains(&analysis.challenge_success_rate),
        "challenge_success_rate out of [0,100] range"
    );
    assert_eq!(
        analysis.provider, setup.alice_ss58,
        "analysis.provider should match the queried account"
    );
}

/// `find_challenge_targets` ranks the bucket's providers. Alice is a
/// newly registered provider with reputation 100, so a threshold of 100
/// excludes her.
#[tokio::test]
async fn test_find_challenge_targets() {
    let _guard = chain_guard().await;

    let setup = match chain_setup().await {
        Some(s) => s,
        None => {
            eprintln!("Chain not reachable — skipping test_find_challenge_targets");
            return;
        }
    };

    let challenger = alice_challenger()
        .await
        .expect("chain was already reachable in chain_setup");

    let targets = challenger
        .find_challenge_targets(setup.bucket_id, 100, 10)
        .await
        .expect("find_challenge_targets should not error");

    assert!(targets.is_empty(), "reputation 100 is not below 100");
}

/// A bucket that does not exist has no providers, so there is nothing to
/// challenge.
#[tokio::test]
async fn test_find_challenge_targets_unknown_bucket() {
    let _guard = chain_guard().await;

    let challenger = match alice_challenger().await {
        Some(c) => c,
        None => {
            eprintln!("Chain not reachable — skipping test_find_challenge_targets_unknown_bucket");
            return;
        }
    };

    let targets = challenger
        .find_challenge_targets(u64::MAX, 100, 10)
        .await
        .expect("find_challenge_targets should not error");

    assert!(targets.is_empty());
}

/// `auto_challenge_strategy` with threshold 0 challenges nobody (no provider
/// has reputation below 0) and returns empty without error.
#[tokio::test]
async fn test_auto_challenge_strategy_no_crash() {
    let _guard = chain_guard().await;

    let setup = match chain_setup().await {
        Some(s) => s,
        None => {
            eprintln!("Chain not reachable — skipping test_auto_challenge_strategy_no_crash");
            return;
        }
    };

    let challenger = alice_challenger()
        .await
        .expect("chain was already reachable in chain_setup");

    let submitted = challenger
        .auto_challenge_strategy(setup.bucket_id, 0, 5)
        .await
        .expect("auto_challenge_strategy should not error");

    assert!(submitted.is_empty());
}
