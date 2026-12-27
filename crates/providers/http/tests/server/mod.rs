// SPDX-License-Identifier: Apache-2.0

//! A provider on a random port and a client that signs every request as
//! `//Alice`, for the suites that send requests through [`SignedClient`].

use crate::common::{
    current_timestamp, make_auth_header, publish_anchor_block, publish_matching_registration,
    serve, test_member_account, test_member_pair, TEST_MEMBER_SEED,
};
use provider_auth::{Authenticator, StaticMembershipResolver};
use provider_http::{ProviderDeps, ProviderState};
use reqwest::{Method, RequestBuilder};
use sp_core::{sr25519, H256};
use std::net::SocketAddr;
use std::sync::Arc;
use storage_primitives::Role;
use tempfile::TempDir;

/// Seed the provider signs with when a suite wants a signing identity. Same
/// key as the client's: the suites only need the signatures to verify, not the
/// two sides to be distinguishable.
pub(crate) const PROVIDER_SEED: &str = TEST_MEMBER_SEED;

/// Release version the test node reports, distinct from any crate's own version.
pub(crate) const NODE_VERSION: &str = "9.9.9-test";

/// Genesis hash the test node signs commitments for.
pub(crate) const GENESIS_HASH: H256 = H256::repeat_byte(0x11);

/// Provider serving on a random port, over its own throwaway backend.
pub(crate) struct TestServer {
    addr: SocketAddr,
    pub client: SignedClient,
    _dir: TempDir,
}

impl TestServer {
    /// `state` picks the identity: seeded (signing) or provider-id only.
    pub(crate) async fn start(state: impl FnOnce(ProviderDeps) -> ProviderState) -> Self {
        let (dir, deps) = Self::deps();
        let state = state(deps);
        publish_matching_registration(&state);
        Self::from_state(state, dir).await
    }

    /// Like [`start`](Self::start), but leaves the chain-state coordinator's
    /// registration unpublished — covers the window before its first refresh,
    /// or a provider the chain does not know about.
    pub(crate) async fn start_unregistered(
        state: impl FnOnce(ProviderDeps) -> ProviderState,
    ) -> Self {
        let (dir, deps) = Self::deps();
        Self::from_state(state(deps), dir).await
    }

    fn deps() -> (TempDir, ProviderDeps) {
        let (storage, dir) = provider_storage::temp_rocksdb();
        let deps = ProviderDeps {
            storage,
            auth: Arc::new(Authenticator::new(StaticMembershipResolver::private(vec![
                (test_member_account(), Role::Admin).into(),
            ]))),
            version: NODE_VERSION,
            genesis_hash: GENESIS_HASH,
        };
        (dir, deps)
    }

    async fn from_state(state: ProviderState, dir: TempDir) -> Self {
        publish_anchor_block(&state);
        let addr = serve(state).await;
        Self {
            addr,
            client: SignedClient::new(),
            _dir: dir,
        }
    }

    pub(crate) fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }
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
pub(crate) struct SignedClient {
    inner: reqwest::Client,
    keypair: sr25519::Pair,
}

impl Default for SignedClient {
    fn default() -> Self {
        Self::new()
    }
}

impl SignedClient {
    pub(crate) fn new() -> Self {
        Self {
            inner: reqwest::Client::new(),
            keypair: test_member_pair(),
        }
    }

    /// Sign for an explicit bucket id (endpoints whose bucket is in the body).
    pub(crate) fn request_bucket(
        &self,
        method: Method,
        url: String,
        bucket_id: u64,
    ) -> RequestBuilder {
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

    pub(crate) fn get(&self, url: String) -> RequestBuilder {
        self.auto(Method::GET, url)
    }

    pub(crate) fn put(&self, url: String) -> RequestBuilder {
        self.auto(Method::PUT, url)
    }

    pub(crate) fn post(&self, url: String) -> RequestBuilder {
        self.auto(Method::POST, url)
    }
}
