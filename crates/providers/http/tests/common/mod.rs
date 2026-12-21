// SPDX-License-Identifier: Apache-2.0

//! Test helpers that both `api_integration` and `auth_integration` use: the
//! test member, the auth header and the chain state a node needs before it
//! serves requests.

#![expect(clippy::unwrap_used, reason = "test code")]

use provider_auth::build_auth_header;
use provider_http::{create_router, ProviderState};
use sp_core::{sr25519, Pair};
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

type AccountId32 = sp_core::crypto::AccountId32;

/// Publish a non-zero anchor block, as the chain-state coordinator does on its
/// first chain read. Before that the node rejects writes with
/// `503 chain_state_not_ready`.
pub(crate) fn publish_anchor_block(state: &ProviderState) {
    state
        .chain_state()
        .current_anchor_block
        .store(1, Ordering::Relaxed);
}

/// Publish a registration snapshot whose `public_key` matches this state's
/// own signing key, as the chain-state coordinator would once the provider
/// is registered on chain — signing endpoints refuse otherwise. Skipped for
/// a keyless state, which has no key to register.
pub(crate) fn publish_matching_registration(state: &ProviderState) {
    let Some(signer) = state.signer() else {
        return;
    };
    state
        .chain_state()
        .provider_info
        .write()
        .replace(provider_types::ProviderInfo {
            multiaddr: "/ip4/127.0.0.1/tcp/3333".to_string(),
            // Must match the server's own signing key — signing refuses when
            // the registered key differs.
            public_key: signer.public_key_bytes().to_vec(),
            stake: 1_000_000_000_000,
            committed_bytes: 0,
            settings: provider_types::ProviderSettings {
                min_duration: 10,
                max_duration: 100_000,
                price_per_byte: 1,
                accepting_primary: true,
                replica_sync_price: None,
                accepting_extensions: true,
                max_capacity: 0,
                min_agreement_bytes: 0,
            },
            stats: Default::default(),
        });
}

/// The account every test signs as.
pub(crate) const TEST_MEMBER_SEED: &str = "//Alice";

/// Derived once per test thread: `//Alice` is a dev *phrase*, so each call
/// would otherwise run PBKDF2 2048 times — tens of ms in a debug build, and
/// this is called several times per test case.
pub(crate) fn test_member_pair() -> sr25519::Pair {
    thread_local! {
        static PAIR: sr25519::Pair =
            sr25519::Pair::from_string(TEST_MEMBER_SEED, None).expect("//Alice is a valid SURI");
    }
    PAIR.with(Clone::clone)
}

pub(crate) fn test_member_account() -> AccountId32 {
    AccountId32::new(test_member_pair().public().0)
}

/// Spawn the provider on a random port and return its address.
pub(crate) async fn serve(state: ProviderState) -> SocketAddr {
    let app = create_router(Arc::new(state), None);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(provider_http::server::serve(
        listener,
        app,
        provider_http::server::ServeConfig::default(),
    ));
    while tokio::net::TcpStream::connect(addr).await.is_err() {
        tokio::task::yield_now().await;
    }
    addr
}

pub(crate) fn current_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is after the Unix epoch")
        .as_secs()
}

/// `Authorization` value signed by `keypair` over
/// `web3storage:<method>:<bucket_id>:<timestamp>`.
pub(crate) fn make_auth_header(
    keypair: &sr25519::Pair,
    method: &str,
    bucket_id: u64,
    timestamp: u64,
) -> String {
    build_auth_header(&keypair.public().0, method, bucket_id, timestamp, |msg| {
        keypair.sign(msg).0
    })
}
