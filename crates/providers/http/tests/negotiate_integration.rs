// SPDX-License-Identifier: Apache-2.0

//! Integration tests for the off-chain term negotiation endpoint.
//!
//! These spin up a real HTTP server (served *with* `ConnectInfo`, matching
//! production in `command.rs`, since the `/negotiate` rate-limit middleware
//! extracts the peer `SocketAddr`) and drive `POST /negotiate` through its
//! happy path, validation failures, the signing/info prerequisites, and the
//! per-IP rate limiter.

use axum::http::StatusCode;
use provider_auth::{Authenticator, StaticMembershipResolver};
use provider_http::{create_router, NegotiateRequest, ProviderDeps, ProviderState, SignedTerms};
use provider_storage::temp_rocksdb;
use provider_types::{PalletConstants, ProviderInfo, ProviderSettings, ProviderStats};
use reqwest::Client;
use serde_json::Value;
use sp_core::{sr25519, Pair};
use sp_runtime::{AccountId32, MultiSignature};
use std::net::SocketAddr;
use std::sync::Arc;
use storage_primitives::{BucketTarget, ReplicaTerms};
use tokio::net::TcpListener;

const PROVIDER_SEED: &str = "//Alice";

/// Test server for the negotiate endpoint. Serves with `ConnectInfo` so the
/// per-IP rate-limit middleware's `SocketAddr` extractor resolves.
struct TestServer {
    addr: SocketAddr,
    client: Client,
    _dir: tempfile::TempDir,
}

/// Deps over a throwaway backend; the caller keeps it alive.
fn test_deps() -> (ProviderDeps, tempfile::TempDir) {
    let (storage, dir) = temp_rocksdb();
    let deps = ProviderDeps {
        storage,
        auth: Arc::new(Authenticator::new(StaticMembershipResolver::private(
            vec![],
        ))),
        version: "test",
        genesis_hash: Default::default(),
    };
    (deps, dir)
}

impl TestServer {
    /// `//Alice`-signed server whose state advertises `info` on-chain, i.e.
    /// every `/negotiate` prerequisite satisfied.
    async fn ready(info: ProviderInfo) -> Self {
        let (deps, dir) = test_deps();
        let state = ProviderState::with_seed(deps, PROVIDER_SEED).expect("//Alice is a valid SURI");
        // Simulate what the coordinator does once registration lands: publish
        // constants, then provider_info. Together these satisfy every
        // `/negotiate` prerequisite.
        state
            .chain_state()
            .current_anchor_block
            .store(100, std::sync::atomic::Ordering::Relaxed);
        *state.chain_state().constants.write() = Some(PalletConstants {
            request_timeout: 200,
        });
        *state.chain_state().provider_info.write() = Some(info);
        Self::serve(Arc::new(state), dir).await
    }

    async fn serve(state: Arc<ProviderState>, dir: tempfile::TempDir) -> Self {
        let app = create_router(state, None);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
        Self {
            addr,
            client: Client::new(),
            _dir: dir,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    async fn negotiate(&self, req: &NegotiateRequest) -> reqwest::Response {
        self.client
            .post(self.url("/negotiate"))
            .json(req)
            .send()
            .await
            .unwrap()
    }

    async fn info(&self) -> Value {
        self.client
            .get(self.url("/info"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }
}

/// Provider settings that accept the [`primary_request`] below: open for
/// primary agreements, listed price 5, duration window [10, 100_000],
/// unlimited capacity.
fn provider_info() -> ProviderInfo {
    ProviderInfo {
        multiaddr: "/ip4/127.0.0.1/tcp/3333".to_string(),
        // Must match the server's signing key (//Alice sr25519) — /negotiate
        // refuses to sign when the registered key differs.
        public_key: alice_public().0.to_vec(),
        stake: 1_000_000_000_000,
        committed_bytes: 0,
        settings: ProviderSettings {
            min_duration: 10,
            max_duration: 100_000,
            price_per_byte: 5,
            accepting_primary: true,
            replica_sync_price: None,
            accepting_extensions: true,
            max_capacity: 0,
            min_agreement_bytes: 0,
        },
        stats: ProviderStats::default(),
        deregister_at: None,
    }
}

fn replica_terms() -> ReplicaTerms<u128, u32> {
    ReplicaTerms {
        sync_balance: 1_000,
        min_sync_interval: 10,
        sync_price: 10,
    }
}

fn primary_request() -> NegotiateRequest {
    NegotiateRequest {
        owner: AccountId32::new([7u8; 32]),
        max_bytes: 1024,
        duration: 50,
        price_per_byte: 5,
        nonce: 0,
        bucket: None,
        replica_params: None,
    }
}

/// `//Alice`'s sr25519 public key — the negotiate handler signs with the same
/// keypair, so signatures must verify under this.
fn alice_public() -> sr25519::Public {
    sr25519::Pair::from_string(PROVIDER_SEED, None)
        .expect("//Alice is a valid SURI")
        .public()
}

#[tokio::test]
async fn negotiate_returns_signed_terms_with_valid_signature() {
    let server = TestServer::ready(provider_info()).await;

    let resp = server.negotiate(&primary_request()).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let signed: SignedTerms = resp.json().await.unwrap();

    // The handler echoes the requested nonce and shape, but pins price to
    // the provider's own listed price (here equal).
    assert_eq!(signed.terms.price_per_byte, 5);
    assert_eq!(signed.terms.max_bytes, 1024);
    assert_eq!(signed.terms.duration, 50);
    assert_eq!(signed.terms.nonce, 0);
    assert_eq!(signed.terms.bucket, BucketTarget::New);
    assert!(signed.terms.replica_params.is_none());

    // The signature must verify under //Alice over blake2_256(signing_payload).
    let hash = sp_crypto_hashing::blake2_256(&signed.terms.signing_payload());
    let sig = match signed.signature {
        MultiSignature::Sr25519(s) => s,
        other => panic!("expected an sr25519 signature, got {other:?}"),
    };
    assert!(
        sr25519::Pair::verify(&sig, hash, &alice_public()),
        "negotiated terms signature did not verify under //Alice"
    );
}

#[tokio::test]
async fn negotiate_valid_until_is_anchor_block_plus_request_timeout() {
    // `current_anchor_block` is the pallet's anchor clock — the block the pallet
    // checks `valid_until` against. Seed a Paseo-scale value to prove the
    // validity window is anchored to it (a parachain-height-based window
    // would be rejected on-chain as already expired).
    let (deps, dir) = test_deps();
    let state = ProviderState::with_seed(deps, PROVIDER_SEED).unwrap();
    state
        .chain_state()
        .current_anchor_block
        .store(29_123_456, std::sync::atomic::Ordering::Relaxed);
    *state.chain_state().constants.write() = Some(PalletConstants {
        request_timeout: 3_600,
    });
    *state.chain_state().provider_info.write() = Some(provider_info());
    let server = TestServer::serve(Arc::new(state), dir).await;

    let resp = server.negotiate(&primary_request()).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let signed: SignedTerms = resp.json().await.unwrap();
    assert_eq!(signed.terms.valid_until, 29_123_456 + 3_600);
}

#[tokio::test]
async fn negotiate_503_when_anchor_block_unknown() {
    // Everything ready except the anchor clock (`current_anchor_block == 0`,
    // i.e. the chain-state coordinator has not processed a finalized block
    // yet): signing would emit terms whose `valid_until` is meaningless on
    // the pallet's clock, so the handler must refuse.
    let (deps, dir) = test_deps();
    let state = ProviderState::with_seed(deps, PROVIDER_SEED).unwrap();
    *state.chain_state().constants.write() = Some(PalletConstants {
        request_timeout: 200,
    });
    *state.chain_state().provider_info.write() = Some(provider_info());
    let server = TestServer::serve(Arc::new(state), dir).await;

    let resp = server.negotiate(&primary_request()).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "chain_state_not_ready");
}

#[tokio::test]
async fn negotiate_503_when_request_timeout_unknown() {
    // The mirror case: clock known but the RequestTimeout constant not yet
    // fetched — an unbounded validity window must not be signed either.
    let (deps, dir) = test_deps();
    let state = ProviderState::with_seed(deps, PROVIDER_SEED).unwrap();
    state
        .chain_state()
        .current_anchor_block
        .store(100, std::sync::atomic::Ordering::Relaxed);
    *state.chain_state().provider_info.write() = Some(provider_info());
    let server = TestServer::serve(Arc::new(state), dir).await;

    let resp = server.negotiate(&primary_request()).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "chain_state_not_ready");
}

#[tokio::test]
async fn negotiate_pins_listed_price_when_client_overpays() {
    let server = TestServer::ready(provider_info()).await;

    // Client proposes more than the listed price; the provider must sign its
    // own (lower) listed price, never the client's inflated number.
    let mut req = primary_request();
    req.price_per_byte = 100;

    let resp = server.negotiate(&req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let signed: SignedTerms = resp.json().await.unwrap();
    assert_eq!(signed.terms.price_per_byte, 5);
}

#[tokio::test]
async fn negotiate_signs_the_requested_nonce() {
    // The provider signs the nonce the owner requests; the pallet checks it
    // against the owner's on-chain counter.
    let server = TestServer::ready(provider_info()).await;

    let mut first_req = primary_request();
    first_req.nonce = 5;
    let first: SignedTerms = server.negotiate(&first_req).await.json().await.unwrap();

    let mut second_req = primary_request();
    second_req.nonce = 9;
    let second: SignedTerms = server.negotiate(&second_req).await.json().await.unwrap();

    assert_eq!(first.terms.nonce, 5);
    assert_eq!(second.terms.nonce, 9);
}

#[tokio::test]
async fn negotiate_accepts_replica_when_sync_price_configured() {
    let mut info = provider_info();
    info.settings.accepting_primary = false; // closed for primary…
    info.settings.replica_sync_price = Some(7); // …but open for replicas.
    let server = TestServer::ready(info).await;

    let mut req = primary_request();
    req.bucket = Some(42);
    req.replica_params = Some(replica_terms());

    let resp = server.negotiate(&req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let signed: SignedTerms = resp.json().await.unwrap();
    assert_eq!(signed.terms.bucket, BucketTarget::Existing(42));
    assert!(signed.terms.replica_params.is_some());
}

#[tokio::test]
async fn negotiate_422_replica_requires_bucket() {
    let mut info = provider_info();
    info.settings.replica_sync_price = Some(7);
    let server = TestServer::ready(info).await;

    // No call redeems a replica quote for a bucket that does not exist yet.
    let mut req = primary_request();
    req.replica_params = Some(replica_terms());

    let resp = server.negotiate(&req).await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "replica_requires_bucket");
}

#[tokio::test]
async fn negotiate_503_when_no_signing_key() {
    // No keypair configured → the handler refuses before doing any work.
    let (deps, dir) = test_deps();
    let server = TestServer::serve(
        Arc::new(ProviderState::with_provider_id(
            deps,
            "0xtest_provider".to_string(),
        )),
        dir,
    )
    .await;

    let resp = server.negotiate(&primary_request()).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "signing_unavailable");
}

#[tokio::test]
async fn negotiate_503_when_provider_info_unavailable() {
    // Keypair present and chain state ready, but no on-chain registration info
    // loaded (the reconciler never published it): the node cannot validate terms
    // it would be bound to, so it must refuse. `provider_info` defaults to `None`.
    let (deps, dir) = test_deps();
    let state = ProviderState::with_seed(deps, PROVIDER_SEED).unwrap();
    state
        .chain_state()
        .current_anchor_block
        .store(100, std::sync::atomic::Ordering::Relaxed);
    *state.chain_state().constants.write() = Some(PalletConstants {
        request_timeout: 200,
    });
    // provider_info intentionally left None.
    let state = Arc::new(state);
    let server = TestServer::serve(state.clone(), dir).await;

    let resp = server.negotiate(&primary_request()).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "provider_info_unavailable");

    // Once on-chain info lands (mirroring the coordinator), negotiation succeeds.
    *state.chain_state().provider_info.write() = Some(provider_info());
    let resp = server.negotiate(&primary_request()).await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn negotiate_503_when_provider_deregistering() {
    // Every prerequisite satisfied, but the provider has announced deregistration:
    // it is winding down and must refuse to sign new terms.
    let mut info = provider_info();
    info.deregister_at = Some(150);
    let server = TestServer::ready(info).await;

    let resp = server.negotiate(&primary_request()).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "provider_deregistering");
}

#[tokio::test]
async fn negotiate_503_when_registered_key_differs_from_local() {
    // Every prerequisite satisfied, but the on-chain public_key is not the
    // node's signing key: signed terms could never be redeemed, so the node
    // must refuse instead of quoting.
    let mut info = provider_info();
    info.public_key = vec![9u8; 32];
    let server = TestServer::ready(info).await;

    let resp = server.negotiate(&primary_request()).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "provider_key_mismatch");
}

// ─── /info readiness flag tests ──────────────────────────────────────────────

#[tokio::test]
async fn info_deregistering_false_for_active_provider() {
    // A fully-ready provider with no pending deregistration shows
    // `readiness.deregistering: false`.
    let server = TestServer::ready(provider_info()).await;
    let body = server.info().await;

    assert_eq!(body["readiness"]["deregistering"], false);
    assert_eq!(body["readiness"]["provider_info_loaded"], true);
    assert_eq!(body["readiness"]["signing_configured"], true);
    // deregister_at absent from provider_registration_info.
    assert!(body["provider_registration_info"]["deregister_at"].is_null());
}

#[tokio::test]
async fn info_deregistering_true_and_block_surfaced_when_announced() {
    // After DeregisterAnnounced, the coordinator re-fetches and publishes an
    // info where deregister_at = Some(150). The /info response must reflect
    // this in both the readiness flag and the raw provider_registration_info.
    let mut info = provider_info();
    info.deregister_at = Some(150);
    let server = TestServer::ready(info).await;

    let body = server.info().await;

    assert_eq!(body["readiness"]["deregistering"], true);
    // Every other readiness flag is still true — the node is still up.
    assert_eq!(body["readiness"]["provider_info_loaded"], true);
    assert_eq!(body["readiness"]["signing_configured"], true);
    // The raw block number surfaces so operators can see when deregistration
    // becomes finalisable.
    assert_eq!(body["provider_registration_info"]["deregister_at"], 150);
}

#[tokio::test]
async fn negotiate_transitions_to_info_unavailable_after_complete_deregister() {
    // Lifecycle: announced → negotiate is blocked → complete_deregister fires
    // → coordinator gets ProviderDeregistered → re-fetches storage which now
    // returns None → clears provider_info. Subsequent negotiate calls should
    // return provider_info_unavailable, not provider_deregistering (the info is
    // just gone at that point).
    let (deps, dir) = test_deps();
    let state = ProviderState::with_seed(deps, PROVIDER_SEED).unwrap();
    state
        .chain_state()
        .current_anchor_block
        .store(100, std::sync::atomic::Ordering::Relaxed);
    *state.chain_state().constants.write() = Some(PalletConstants {
        request_timeout: 200,
    });
    // Phase 1: deregistration announced.
    let mut deregistering = provider_info();
    deregistering.deregister_at = Some(150);
    *state.chain_state().provider_info.write() = Some(deregistering);
    let state = Arc::new(state);
    let server = TestServer::serve(state.clone(), dir).await;

    let resp = server.negotiate(&primary_request()).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        resp.json::<Value>().await.unwrap()["error"],
        "provider_deregistering"
    );

    // Phase 2: complete_deregister — coordinator clears provider_info
    // (same as when the storage query returns None).
    *state.chain_state().provider_info.write() = None;

    let resp = server.negotiate(&primary_request()).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        resp.json::<Value>().await.unwrap()["error"],
        "provider_info_unavailable"
    );

    // /info reflects both cleared flags.
    let body = server.info().await;
    assert_eq!(body["readiness"]["deregistering"], false);
    assert_eq!(body["readiness"]["provider_info_loaded"], false);
    assert!(body["provider_registration_info"].is_null());
}

#[tokio::test]
async fn negotiate_recovers_after_deregister_cancelled() {
    // Lifecycle: announced → negotiate blocked → DeregisterCancelled fires →
    // coordinator re-fetches storage which now reports deregister_at = None →
    // negotiate signs again. Mirrors the coordinator clearing the deregistering
    // state when a provider backs out of winding down.
    let (deps, dir) = test_deps();
    let state = ProviderState::with_seed(deps, PROVIDER_SEED).unwrap();
    state
        .chain_state()
        .current_anchor_block
        .store(100, std::sync::atomic::Ordering::Relaxed);
    *state.chain_state().constants.write() = Some(PalletConstants {
        request_timeout: 200,
    });
    let mut deregistering = provider_info();
    deregistering.deregister_at = Some(150);
    *state.chain_state().provider_info.write() = Some(deregistering);
    let state = Arc::new(state);
    let server = TestServer::serve(state.clone(), dir).await;

    // Announced: refused.
    let resp = server.negotiate(&primary_request()).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        resp.json::<Value>().await.unwrap()["error"],
        "provider_deregistering"
    );

    // Cancelled: coordinator re-publishes info with deregister_at back to None.
    *state.chain_state().provider_info.write() = Some(provider_info());

    let resp = server.negotiate(&primary_request()).await;
    assert_eq!(resp.status(), StatusCode::OK);

    // /info confirms the flag cleared while the provider stays registered.
    let body = server.info().await;
    assert_eq!(body["readiness"]["deregistering"], false);
    assert_eq!(body["readiness"]["provider_info_loaded"], true);
    assert!(body["provider_registration_info"]["deregister_at"].is_null());
}

#[tokio::test]
async fn negotiate_422_price_below_listed() {
    let server = TestServer::ready(provider_info()).await;

    let mut req = primary_request();
    req.price_per_byte = 1; // below the listed 5

    let resp = server.negotiate(&req).await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "price_below_listed");
    // u128 fields are serialized as strings.
    assert_eq!(body["details"]["proposed"], "1");
    assert_eq!(body["details"]["listed"], "5");
}

#[tokio::test]
async fn negotiate_422_duration_out_of_bounds() {
    let server = TestServer::ready(provider_info()).await;

    let mut req = primary_request();
    req.duration = 5; // below min_duration 10

    let resp = server.negotiate(&req).await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "duration_out_of_bounds");
    assert_eq!(body["details"]["min"], 10);
    assert_eq!(body["details"]["max"], 100_000);
}

#[tokio::test]
async fn negotiate_422_capacity_exceeded() {
    let mut info = provider_info();
    info.settings.max_capacity = 2048;
    info.committed_bytes = 1536; // only 512 bytes free
    let server = TestServer::ready(info).await;

    let resp = server.negotiate(&primary_request()).await; // wants 1024
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "capacity_exceeded");
    assert_eq!(body["details"]["requested"], 1024);
}

#[tokio::test]
async fn negotiate_422_max_bytes_below_minimum() {
    let mut info = provider_info();
    info.settings.min_agreement_bytes = 2048;
    let server = TestServer::ready(info).await;

    let resp = server.negotiate(&primary_request()).await; // wants 1024
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "max_bytes_below_minimum");
    assert_eq!(body["details"]["requested"], 1024);
    assert_eq!(body["details"]["min_agreement_bytes"], 2048);
}

#[tokio::test]
async fn negotiate_accepts_max_bytes_equal_to_minimum() {
    let mut info = provider_info();
    info.settings.min_agreement_bytes = 1024;
    let server = TestServer::ready(info).await;

    let resp = server.negotiate(&primary_request()).await; // wants 1024
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn negotiate_422_zero_bytes() {
    let server = TestServer::ready(provider_info()).await;

    let mut req = primary_request();
    req.max_bytes = 0;

    let resp = server.negotiate(&req).await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "invalid_max_bytes_request");
}

#[tokio::test]
async fn negotiate_422_not_accepting_primary() {
    let mut info = provider_info();
    info.settings.accepting_primary = false;
    let server = TestServer::ready(info).await;

    let resp = server.negotiate(&primary_request()).await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "not_accepting_primary");
}

#[tokio::test]
async fn negotiate_422_not_accepting_replicas() {
    // replica_sync_price is None by default → replica requests are rejected.
    let server = TestServer::ready(provider_info()).await;

    let mut req = primary_request();
    req.bucket = Some(1);
    req.replica_params = Some(replica_terms());

    let resp = server.negotiate(&req).await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "not_accepting_replicas");
}

#[tokio::test]
async fn negotiate_rate_limited_after_burst() {
    let server = TestServer::ready(provider_info()).await;

    // Burst capacity is 16 with a 5/s refill. Fire well past the burst
    // concurrently from the same (loopback) IP so the shared per-IP bucket
    // drains and at least one request is throttled with 429.
    let mut handles = Vec::new();
    for _ in 0..40 {
        let client = server.client.clone();
        let url = server.url("/negotiate");
        let req = primary_request();
        handles.push(tokio::spawn(async move {
            client.post(url).json(&req).send().await.unwrap().status()
        }));
    }

    let mut ok = 0;
    let mut limited = 0;
    for h in handles {
        match h.await.unwrap() {
            StatusCode::OK => ok += 1,
            StatusCode::TOO_MANY_REQUESTS => limited += 1,
            other => panic!("unexpected status from /negotiate under load: {other}"),
        }
    }

    assert!(ok > 0, "expected some requests to succeed");
    assert!(
        limited > 0,
        "expected the per-IP rate limiter to reject part of a 40-request burst"
    );
}
