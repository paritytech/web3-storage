// SPDX-License-Identifier: Apache-2.0

//! Shared test helpers for the provider-http integration suites.
//!
//! Tests use [`SignedClient`] to sign every request as `//Alice`.

// Each integration suite compiles this module in its own test crate and uses only a
// subset of it, so per-crate analysis flags the rest.
#![allow(dead_code)]

use provider_auth::{build_auth_header, Authenticator, StaticMembershipResolver};
use provider_http::{create_router, ProviderDeps, ProviderState};
use reqwest::{Method, RequestBuilder};
use sp_core::{sr25519, Pair};
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use storage_primitives::Role;
use tempfile::TempDir;

type AccountId32 = sp_core::crypto::AccountId32;

/// Seed the provider signs with when a suite wants a signing identity. Same
/// key as the client's: the suites only need the signatures to verify, not the
/// two sides to be distinguishable.
pub const PROVIDER_SEED: &str = TEST_MEMBER_SEED;

/// Provider serving on a random port, over its own throwaway backend.
pub struct TestServer {
    addr: SocketAddr,
    pub client: SignedClient,
    pub state: Arc<ProviderState>,
    _dir: TempDir,
}

impl TestServer {
    /// `state` picks the identity: seeded (signing) or provider-id only.
    pub async fn start(state: impl FnOnce(ProviderDeps) -> ProviderState) -> Self {
        let (dir, deps) = Self::deps();
        let state = state(deps);
        publish_matching_registration(&state);
        Self::from_state(state, dir, true).await
    }

    /// Like [`start`](Self::start), but the node has not caught up with the
    /// chain yet; call `state.mark_caught_up()` to finish.
    pub async fn start_syncing(state: impl FnOnce(ProviderDeps) -> ProviderState) -> Self {
        let (dir, deps) = Self::deps();
        let state = state(deps);
        publish_matching_registration(&state);
        Self::from_state(state, dir, false).await
    }

    /// Like [`start`](Self::start), but leaves the chain-state coordinator's
    /// registration unpublished — covers the window before its first refresh,
    /// or a provider the chain does not know about.
    pub async fn start_unregistered(state: impl FnOnce(ProviderDeps) -> ProviderState) -> Self {
        let (dir, deps) = Self::deps();
        Self::from_state(state(deps), dir, true).await
    }

    fn deps() -> (TempDir, ProviderDeps) {
        let (storage, dir) = provider_storage::temp_rocksdb();
        let deps = ProviderDeps {
            storage,
            auth: Arc::new(Authenticator::new(StaticMembershipResolver::private(vec![
                (test_member_account(), Role::Admin).into(),
            ]))),
        };
        (dir, deps)
    }

    async fn from_state(state: ProviderState, dir: TempDir, caught_up: bool) -> Self {
        publish_anchor_block(&state);
        if caught_up {
            state.mark_caught_up();
        }
        let state = Arc::new(state);
        let (addr, client) = serve_shared(state.clone()).await;
        Self {
            addr,
            client,
            state,
            _dir: dir,
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }
}

/// Publish a non-zero anchor block, as the chain-state coordinator does on its
/// first chain read. Before that the node rejects writes with
/// `503 chain_state_not_ready`.
pub fn publish_anchor_block(state: &ProviderState) {
    state
        .chain_state()
        .current_anchor_block
        .store(1, Ordering::Relaxed);
}

/// Publish a registration snapshot whose `public_key` matches this state's
/// own signing key, as the chain-state coordinator would once the provider
/// is registered on chain — signing endpoints refuse otherwise. Skipped for
/// a keyless state, which has no key to register.
pub fn publish_matching_registration(state: &ProviderState) {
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
            deregister_at: None,
        });
}

/// The account every test signs as.
pub const TEST_MEMBER_SEED: &str = "//Alice";

/// Derived once per test thread: `//Alice` is a dev *phrase*, so each call
/// would otherwise run PBKDF2 2048 times — tens of ms in a debug build, and
/// this is called several times per test case.
pub fn test_member_pair() -> sr25519::Pair {
    thread_local! {
        static PAIR: sr25519::Pair =
            sr25519::Pair::from_string(TEST_MEMBER_SEED, None).expect("//Alice is a valid SURI");
    }
    PAIR.with(|pair| pair.clone())
}

pub fn test_member_account() -> AccountId32 {
    AccountId32::new(test_member_pair().public().0)
}

/// Spawn the provider on a random port and return its address plus a
/// [`SignedClient`].
pub async fn serve(state: ProviderState) -> (SocketAddr, SignedClient) {
    state.mark_caught_up();
    serve_shared(Arc::new(state)).await
}

/// Serve `state` as it is: the caller decides whether the node has caught up.
pub async fn serve_shared(state: Arc<ProviderState>) -> (SocketAddr, SignedClient) {
    let app = create_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    while tokio::net::TcpStream::connect(addr).await.is_err() {
        tokio::task::yield_now().await;
    }
    (addr, SignedClient::new())
}

pub fn current_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is after the Unix epoch")
        .as_secs()
}

/// `Authorization` value signed by `keypair` over
/// `web3storage:<method>:<bucket_id>:<timestamp>`.
pub fn make_auth_header(
    keypair: &sr25519::Pair,
    method: &str,
    bucket_id: u64,
    timestamp: u64,
) -> String {
    build_auth_header(&keypair.public().0, method, bucket_id, timestamp, |msg| {
        keypair.sign(msg).0
    })
}

/// Bucket id from a `?bucket_id=` query param.
fn parse_bucket_id(url: &str) -> Option<u64> {
    let (_, query) = url.split_once('?')?;
    let (_, rest) = query.split_once("bucket_id=")?;
    rest.split(|c: char| !c.is_ascii_digit())
        .find(|t| !t.is_empty())?
        .parse()
        .ok()
}

/// `reqwest::Client` that signs every request as the test member.
///
/// Verb methods infer the bucket from the URL, defaulting to `1`. For an
/// endpoint (`/node`, `/commit`, `/delete`) targeting a bucket other than `1`,
/// sign explicitly with [`SignedClient::request_bucket`].
pub struct SignedClient {
    inner: reqwest::Client,
    keypair: sr25519::Pair,
}

impl Default for SignedClient {
    fn default() -> Self {
        Self::new()
    }
}

impl SignedClient {
    pub fn new() -> Self {
        Self {
            inner: reqwest::Client::new(),
            keypair: test_member_pair(),
        }
    }

    /// Sign for an explicit bucket id (endpoints whose bucket is in the body).
    pub fn request_bucket(&self, method: Method, url: String, bucket_id: u64) -> RequestBuilder {
        let header = make_auth_header(
            &self.keypair,
            method.as_str(),
            bucket_id,
            current_timestamp(),
        );
        self.inner
            .request(method, url)
            .header(reqwest::header::AUTHORIZATION, header)
    }

    fn auto(&self, method: Method, url: String) -> RequestBuilder {
        let bucket_id = parse_bucket_id(&url).unwrap_or(1);
        self.request_bucket(method, url, bucket_id)
    }

    pub fn get(&self, url: String) -> RequestBuilder {
        self.auto(Method::GET, url)
    }

    pub fn put(&self, url: String) -> RequestBuilder {
        self.auto(Method::PUT, url)
    }

    pub fn post(&self, url: String) -> RequestBuilder {
        self.auto(Method::POST, url)
    }
}
