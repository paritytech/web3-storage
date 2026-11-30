// SPDX-License-Identifier: Apache-2.0

//! Integration tests for the provider node HTTP API.
//!
//! These tests spin up a real HTTP server and test the full request/response cycle.

mod common;

use axum::http::StatusCode;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use codec::Encode;
use provider_http::ProviderState;
use provider_types::KeyScheme;
use reqwest::Method;
use serde_json::{json, Value};
use sp_core::crypto::Ss58Codec;
use sp_core::{sr25519, Pair, H256};
use storage_primitives::{Commitment, CommitmentPayload};

use common::TestServer;

impl TestServer {
    /// Signing provider (`//Alice`): endpoints that sign commitments work.
    async fn new() -> Self {
        Self::new_with_scheme(KeyScheme::Sr25519).await
    }

    /// Signing provider (`//Alice`) under the given scheme.
    async fn new_with_scheme(scheme: KeyScheme) -> Self {
        Self::start(move |deps| {
            ProviderState::with_seed_scheme(deps, common::PROVIDER_SEED, scheme)
                .expect("//Alice is a valid SURI")
        })
        .await
    }

    /// No signing key, so signing-bound endpoints must answer 503 rather than
    /// emit zero-byte placeholder signatures.
    async fn new_unsigned() -> Self {
        Self::start(|deps| ProviderState::with_provider_id(deps, "0xtest_provider".to_string()))
            .await
    }

    /// Signing provider (`//Alice`) with no on-chain registration published,
    /// so signing-bound endpoints must answer 503 rather than sign with a key
    /// the chain does not (yet) know about.
    async fn new_unregistered() -> Self {
        Self::start_unregistered(|deps| {
            ProviderState::with_seed(deps, common::PROVIDER_SEED).expect("//Alice is a valid SURI")
        })
        .await
    }
}

#[tokio::test]
async fn test_health_endpoint() {
    let server = TestServer::new().await;

    let response = server
        .client
        .get(server.url("/health"))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body: Value = response.json().await.unwrap();
    assert_eq!(body["status"], "healthy");
    assert!(body["version"].is_string());
}

/// Signing provider that has not caught up with the chain yet.
async fn syncing_server() -> TestServer {
    TestServer::start_syncing(|deps| {
        ProviderState::with_seed(deps, common::PROVIDER_SEED).expect("//Alice is a valid SURI")
    })
    .await
}

#[tokio::test]
async fn syncing_node_answers_503_provider_syncing_on_every_gated_route() {
    let server = syncing_server().await;
    let requests = [
        server.client.put(server.url("/node")),
        server.client.get(server.url("/node")),
        server.client.get(server.url("/read")),
        server.client.post(server.url("/negotiate")),
        server.client.get(server.url("/stats")),
    ];

    for request in requests {
        let response = request.send().await.unwrap();
        let status = response.status();
        let body: Value = response.json().await.unwrap();
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(body["error"], "provider_syncing");
    }
}

#[tokio::test]
async fn health_reports_syncing_until_the_node_caught_up() {
    let server = syncing_server().await;

    let response = server
        .client
        .get(server.url("/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["status"], "syncing");
    assert!(body["version"].is_string());

    server.state.mark_caught_up();

    let response = server
        .client
        .get(server.url("/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["status"], "healthy");
    assert!(body["version"].is_string());
}

#[tokio::test]
async fn info_serves_while_syncing_and_reports_the_flag() {
    let server = syncing_server().await;

    let response = server.client.get(server.url("/info")).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["readiness"]["caught_up"], false);

    server.state.mark_caught_up();

    let body: Value = server
        .client
        .get(server.url("/info"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["readiness"]["caught_up"], true);
}

#[tokio::test]
async fn requests_are_served_after_the_node_caught_up() {
    let server = syncing_server().await;
    server.state.mark_caught_up();

    let response = server
        .client
        .get(server.url("/stats"))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_info_endpoint() {
    let server = TestServer::new().await;

    let response = server.client.get(server.url("/info")).send().await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let expect_provider_id = sr25519::Pair::from_string(common::PROVIDER_SEED, None)
        .expect("Invalid provider seed")
        .public()
        .to_ss58check();

    let body: Value = response.json().await.unwrap();
    assert_eq!(body["provider_id"], expect_provider_id);

    // `TestServer::new` seeds a signing key and a matching on-chain
    // registration, so readiness must reflect "can sign and negotiate".
    assert_eq!(body["readiness"]["signing_configured"], true);
    assert_eq!(body["readiness"]["provider_info_loaded"], true);
}

#[tokio::test]
async fn test_upload_and_download_node() {
    let server = TestServer::new().await;

    // Create test data
    let data = b"Hello, World!";
    let hash = storage_primitives::hash_leaf(data);
    let hash_hex = format!("{hash:#x}");

    // Upload node
    let upload_response = server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "hash": hash_hex,
            "data": BASE64.encode(data),
            "children": null
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(upload_response.status(), StatusCode::OK);

    let body: Value = upload_response.json().await.unwrap();
    assert_eq!(body["stored"], true);

    // Download node
    let download_response = server
        .client
        .get(server.url(&format!("/node?bucket_id=1&hash={hash_hex}")))
        .send()
        .await
        .unwrap();

    assert_eq!(download_response.status(), StatusCode::OK);

    let body: Value = download_response.json().await.unwrap();
    assert_eq!(body["hash"], hash_hex);

    let downloaded_data = BASE64.decode(body["data"].as_str().unwrap()).unwrap();
    assert_eq!(downloaded_data, data);

    // A bare hex request gets the `0x`-prefixed hash back.
    let body: Value = server
        .client
        .get(server.url(&format!("/node?bucket_id=1&hash={}", &hash_hex[2..])))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["hash"], hash_hex);
}

#[tokio::test]
async fn test_check_exists() {
    let server = TestServer::new().await;

    // Upload a node first
    let data = b"Test data for exists check";
    let hash = storage_primitives::hash_leaf(data);
    let hash_hex = format!("{hash:#x}");

    server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "hash": hash_hex,
            "data": BASE64.encode(data),
            "children": null
        }))
        .send()
        .await
        .unwrap();

    // Check exists
    let non_existent_hash = "0x0000000000000000000000000000000000000000000000000000000000000001";

    let response = server
        .client
        .post(server.url("/exists"))
        .json(&json!({
            "bucket_id": 1,
            "hashes": [hash_hex, non_existent_hash]
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body: Value = response.json().await.unwrap();
    let exists = body["exists"].as_array().unwrap();
    let missing = body["missing"].as_array().unwrap();

    assert!(exists.iter().any(|h| h.as_str().unwrap() == hash_hex));
    assert!(missing
        .iter()
        .any(|h| h.as_str().unwrap() == non_existent_hash));
}

/// Upload `data` as a leaf chunk of bucket 1 and return its hash.
async fn upload_chunk(server: &TestServer, data: &[u8]) -> (H256, reqwest::Response) {
    let hash = storage_primitives::hash_leaf(data);
    let response = server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "hash": format!("{hash:#x}"),
            "data": BASE64.encode(data),
            "children": null
        }))
        .send()
        .await
        .unwrap();
    (hash, response)
}

#[tokio::test]
async fn upload_and_commit_on_condemned_bucket_return_gone() {
    let mut storage = None;
    let server = TestServer::start(|deps| {
        storage = Some(deps.storage.clone());
        ProviderState::with_seed(deps, common::PROVIDER_SEED).expect("//Alice is a valid SURI")
    })
    .await;
    let storage = storage.unwrap();

    let (stored, response) = upload_chunk(&server, b"stored before condemnation").await;
    assert_eq!(response.status(), StatusCode::OK);
    let (late, response) = upload_chunk(&server, b"stored, committed too late").await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = server
        .client
        .post(server.url("/commit"))
        .json(&json!({ "bucket_id": 1, "data_roots": [format!("{stored:#x}")] }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    storage.condemn_bucket(1).unwrap();
    let leaf_count = |server: &TestServer| {
        let request = server.client.get(server.url("/commitment?bucket_id=1"));
        async move {
            let body: Value = request.send().await.unwrap().json().await.unwrap();
            body["leaf_count"].clone()
        }
    };
    let before = leaf_count(&server).await;

    let (_, response) = upload_chunk(&server, b"uploaded after condemnation").await;
    assert_eq!(response.status(), StatusCode::GONE);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"], "bucket_condemned");
    assert_eq!(body["details"]["bucket_id"], 1);

    let response = server
        .client
        .post(server.url("/commit"))
        .json(&json!({ "bucket_id": 1, "data_roots": [format!("{late:#x}")] }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::GONE);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"], "bucket_condemned");
    assert_eq!(body["details"]["bucket_id"], 1);

    assert_eq!(leaf_count(&server).await, before);
}

#[tokio::test]
async fn test_commit_and_get_commitment() {
    let server = TestServer::new().await;

    // Upload a data root (leaf chunk)
    let data = b"Chunk data for commit test";
    let hash = storage_primitives::hash_leaf(data);
    let hash_hex = format!("{hash:#x}");

    server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "hash": hash_hex,
            "data": BASE64.encode(data),
            "children": null
        }))
        .send()
        .await
        .unwrap();

    // Commit
    let commit_response = server
        .client
        .post(server.url("/commit"))
        .json(&json!({
            "bucket_id": 1,
            "data_roots": [hash_hex],
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(commit_response.status(), StatusCode::OK);

    let body: Value = commit_response.json().await.unwrap();
    assert!(body["mmr_root"].is_string());
    assert_eq!(body["start_seq"], 0);
    assert_eq!(body["leaf_indices"], json!([0]));
    assert!(body["provider_signature"].is_string());

    // Get commitment
    let commitment_response = server
        .client
        .get(server.url("/commitment?bucket_id=1"))
        .send()
        .await
        .unwrap();

    assert_eq!(commitment_response.status(), StatusCode::OK);

    let body: Value = commitment_response.json().await.unwrap();
    assert_eq!(body["bucket_id"], 1);
    assert_eq!(body["leaf_count"], 1);
}

#[tokio::test]
async fn test_upload_with_invalid_hash_fails() {
    let server = TestServer::new().await;

    let data = b"Some data";
    let wrong_hash = "0x0000000000000000000000000000000000000000000000000000000000000001";

    let response = server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "hash": wrong_hash,
            "data": BASE64.encode(data),
            "children": null
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"], "invalid_hash");
}

// Chunks and internal nodes are hashed with different prefixes, so a hash
// computed without the prefix for the node's kind is never accepted.
#[tokio::test]
async fn test_upload_rejects_untagged_chunk_and_node_hashes() {
    let server = TestServer::new().await;

    let data = b"untagged chunk";
    let response = server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "hash": format!("{:#x}", storage_primitives::blake2_256(data)),
            "data": BASE64.encode(data),
            "children": null
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"], "invalid_hash");

    let left = storage_primitives::hash_leaf(b"left");
    let right = storage_primitives::hash_leaf(b"right");
    let response = server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "hash": format!("{:#x}", H256::zero()),
            "children": [
                format!("{left:#x}"),
                format!("{right:#x}"),
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"], "invalid_hash");
}

#[tokio::test]
async fn test_upload_internal_node_with_missing_children_fails() {
    let server = TestServer::new().await;

    let child1 = "0x0000000000000000000000000000000000000000000000000000000000000001";
    let child2 = "0x0000000000000000000000000000000000000000000000000000000000000002";

    let hash = storage_primitives::hash_children(
        child1.parse::<sp_core::H256>().unwrap(),
        child2.parse::<sp_core::H256>().unwrap(),
    );
    let hash_hex = format!("{hash:#x}");

    let response = server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "hash": hash_hex,
            "children": [child1, child2]
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"], "children_missing");
}

#[tokio::test]
async fn test_upload_internal_node_rejects_children_that_are_not_a_pair() {
    let server = TestServer::new().await;

    // The child count is checked before anything is looked up, so the
    // child does not need to exist.
    let child_hash = H256::repeat_byte(0x11);
    let child_hex = format!("{child_hash:#x}");

    let hash = storage_primitives::hash_children(child_hash, child_hash);
    let response = server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "hash": format!("{hash:#x}"),
            "children": [child_hex],
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"], "invalid_child_count");
    assert_eq!(body["details"]["expected"], 2);
    assert_eq!(body["details"]["actual"], 1);
}

#[tokio::test]
async fn test_upload_node_rejects_oversized_leaf_and_body() {
    let server = TestServer::new().await;
    let max = storage_primitives::DEFAULT_CHUNK_SIZE as usize;

    let put = |data: Vec<u8>| {
        let hash = storage_primitives::hash_leaf(&data);
        let request = server.client.put(server.url("/node")).json(&json!({
            "bucket_id": 1,
            "hash": format!("{hash:#x}"),
            "data": BASE64.encode(&data),
            "children": null,
        }));
        async move { request.send().await.unwrap() }
    };

    let response = put(vec![7u8; max]).await;
    assert_eq!(response.status(), StatusCode::OK);

    let response = put(vec![7u8; max + 1]).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"], "chunk_too_large");
    assert_eq!(body["details"]["size"], max + 1);
    assert_eq!(body["details"]["max"], max);

    // Over the request body limit once base64-encoded.
    let response = put(vec![7u8; 4 * max]).await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn test_upload_node_rejects_both_or_neither_of_data_and_children() {
    let server = TestServer::new().await;

    let (left, right) = (H256::from_low_u64_be(1), H256::from_low_u64_be(2));
    let hash = storage_primitives::hash_children(left, right);
    for request in [
        json!({
            "bucket_id": 1,
            "hash": format!("{hash:#x}"),
            "data": BASE64.encode(b"unrelated bytes"),
            "children": [format!("{left:#x}"), format!("{right:#x}")],
        }),
        json!({ "bucket_id": 1, "hash": format!("{hash:#x}") }),
    ] {
        let response = server
            .client
            .put(server.url("/node"))
            .json(&request)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["error"], "invalid_node");
    }
}

// An internal node is its two children: both download paths return them and
// no `data`.
#[tokio::test]
async fn test_download_internal_node_returns_its_children() {
    let server = TestServer::new().await;

    let mut child_hexes = Vec::new();
    for chunk in [b"left-chunk".as_slice(), b"right-chunk".as_slice()] {
        let chunk_hash = storage_primitives::hash_leaf(chunk);
        child_hexes.push(format!("{chunk_hash:#x}"));
        server
            .client
            .put(server.url("/node"))
            .json(&json!({
                "bucket_id": 1,
                "hash": format!("{chunk_hash:#x}"),
                "data": BASE64.encode(chunk),
            }))
            .send()
            .await
            .unwrap();
    }

    let hash = storage_primitives::hash_children(
        storage_primitives::hash_leaf(b"left-chunk"),
        storage_primitives::hash_leaf(b"right-chunk"),
    );
    let hash_hex = format!("{hash:#x}");

    let response = server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "hash": hash_hex,
            "children": child_hexes,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let response = server
        .client
        .get(server.url(&format!("/node?bucket_id=1&hash={hash_hex}")))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["children"], json!(child_hexes));
    assert!(body.get("data").is_none());

    let response = server
        .client
        .post(server.url("/fetch_nodes"))
        .json(&json!({
            "bucket_id": 1,
            "hashes": [hash_hex],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    let node = &body["nodes"].as_array().unwrap()[0];
    assert_eq!(node["children"], json!(child_hexes));
    assert!(node.get("data").is_none());
}

#[tokio::test]
async fn test_full_upload_commit_read_flow() {
    let server = TestServer::new().await;

    // Step 1: Upload multiple chunks
    let chunks: Vec<&[u8]> = vec![b"Chunk 1 data", b"Chunk 2 data", b"Chunk 3 data"];
    let mut chunk_hashes = Vec::new();

    for chunk in &chunks {
        let hash = storage_primitives::hash_leaf(chunk);
        let hash_hex = format!("{hash:#x}");
        chunk_hashes.push(hash_hex.clone());

        let response = server
            .client
            .put(server.url("/node"))
            .json(&json!({
                "bucket_id": 1,
                "hash": hash_hex,
                "data": BASE64.encode(chunk),
                "children": null
            }))
            .send()
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }

    // Step 2: Build a simple internal node (just use first chunk as root for simplicity)
    let data_root = &chunk_hashes[0];

    // Step 3: Commit
    let commit_response = server
        .client
        .post(server.url("/commit"))
        .json(&json!({
            "bucket_id": 1,
            "data_roots": [data_root],
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(commit_response.status(), StatusCode::OK);

    let commit_body: Value = commit_response.json().await.unwrap();
    assert!(commit_body["mmr_root"].is_string());

    // Step 4: Read back
    let read_response = server
        .client
        .get(server.url(&format!(
            "/read?bucket_id=1&data_root={data_root}&offset=0&length=100"
        )))
        .send()
        .await
        .unwrap();

    assert_eq!(read_response.status(), StatusCode::OK);

    let read_body: Value = read_response.json().await.unwrap();
    assert!(read_body["chunks"].is_array());
}

// ─────────────────────────────────────────────────────────────────────────────
// Signing security: commit/commitment endpoints must never emit a placeholder
// 64-zero-byte "signature" when the provider has no keypair configured.
// They must refuse with 503 Service Unavailable instead.
// ─────────────────────────────────────────────────────────────────────────────

/// Upload a single chunk and commit it. Returns the chunk hash hex and
/// the parsed commit-response body.
async fn upload_and_commit(server: &TestServer, bucket_id: u64) -> (String, Value) {
    let data = b"chunk-for-signature-tests";
    let hash = storage_primitives::hash_leaf(data);
    let hash_hex = format!("{hash:#x}");

    let resp = server
        .client
        .request_bucket(Method::PUT, server.url("/node"), bucket_id)
        .json(&json!({
            "bucket_id": bucket_id,
            "hash": hash_hex,
            "data": BASE64.encode(data),
            "children": null,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let commit_resp = server
        .client
        .request_bucket(Method::POST, server.url("/commit"), bucket_id)
        .json(&json!({
            "bucket_id": bucket_id,
            "data_roots": [hash_hex],
        }))
        .send()
        .await
        .unwrap();

    let status = commit_resp.status();
    let body: Value = commit_resp.json().await.unwrap();
    assert_eq!(status, StatusCode::OK, "commit failed: {body:?}");
    (hash_hex, body)
}

/// `//Alice`'s sr25519 public key, used to verify signatures from the server.
fn alice_public() -> sr25519::Public {
    common::test_member_pair().public()
}

/// Decode a `provider_signature` field: 0x-prefixed hex of a SCALE-encoded
/// `MultiSignature`, as emitted by `ProviderState::sign`.
fn decode_provider_signature(sig_hex: &str) -> sp_runtime::MultiSignature {
    use codec::Decode;
    let bytes = array_bytes::hex2bytes(sig_hex).expect("signature hex parses");
    sp_runtime::MultiSignature::decode(&mut &bytes[..]).expect("valid SCALE MultiSignature")
}

/// Expect the signature to be the Sr25519 variant and unwrap it.
fn expect_sr25519(sig: sp_runtime::MultiSignature) -> sr25519::Signature {
    match sig {
        sp_runtime::MultiSignature::Sr25519(sig) => sig,
        other => panic!("expected an Sr25519 signature, got {other:?}"),
    }
}

#[tokio::test]
async fn commit_returns_valid_sr25519_signature_over_commitment_payload() {
    // The whole point of the zero-byte-signing fix: when a key IS configured,
    // the server must produce a real sr25519 signature that verifies under the
    // provider's public key against the exact bytes the pallet will hash.
    let server = TestServer::new().await;
    let bucket_id = 7;

    let (_chunk_hash, body) = upload_and_commit(&server, bucket_id).await;

    let mmr_root_hex = body["mmr_root"].as_str().expect("mmr_root present");
    let start_seq = body["start_seq"].as_u64().expect("start_seq present");
    let sig_hex = body["provider_signature"]
        .as_str()
        .expect("provider_signature present");

    // Defensive: if the zero-byte placeholder ever returns, this catches it.
    let sig = expect_sr25519(decode_provider_signature(sig_hex));
    assert_ne!(
        sig.0, [0u8; 64],
        "server returned zero-byte placeholder instead of a real signature"
    );

    // Reconstruct exactly what the handler signed: CommitmentPayload with
    // the real post-commit leaf_count (no longer hardcoded 0).
    let mmr_root: H256 = mmr_root_hex.parse().unwrap();
    let leaf_count = body["leaf_count"]
        .as_u64()
        .expect("leaf_count present in /commit response");
    let payload = CommitmentPayload::new(
        bucket_id,
        Commitment {
            mmr_root,
            start_seq,
            leaf_count,
        },
    );
    let encoded = payload.encode();

    assert!(
        sr25519::Pair::verify(&sig, &encoded, &alice_public()),
        "signature did not verify against //Alice over the expected commitment payload"
    );
}

#[tokio::test]
async fn checkpoint_signature_verifies_with_real_leaf_count() {
    // `/checkpoint-signature` signs the payload with the *real* leaf_count
    // (unlike /commit which uses 0). Verify both that a real signature comes
    // back and that it round-trips against the public key.
    let server = TestServer::new().await;
    let bucket_id = 8;

    upload_and_commit(&server, bucket_id).await;

    let resp = server
        .client
        .get(server.url(&format!("/checkpoint-signature?bucket_id={bucket_id}")))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();

    let mmr_root = body["mmr_root"].as_str().unwrap().parse::<H256>().unwrap();
    let start_seq = body["start_seq"].as_u64().unwrap();
    let leaf_count = body["leaf_count"].as_u64().unwrap();
    assert!(leaf_count > 0, "leaf_count must be the real on-disk value");

    let sig = expect_sr25519(decode_provider_signature(
        body["provider_signature"].as_str().unwrap(),
    ));
    assert_ne!(sig.0, [0u8; 64]);

    let payload = CommitmentPayload::new(
        bucket_id,
        Commitment {
            mmr_root,
            start_seq,
            leaf_count,
        },
    );
    assert!(sr25519::Pair::verify(
        &sig,
        payload.encode(),
        &alice_public()
    ));
}

#[tokio::test]
async fn commitment_signature_does_not_verify_under_a_different_key() {
    // Negative control: //Bob must not be able to take credit for //Alice's
    // signature. Catches accidental no-op verifiers.
    let server = TestServer::new().await;
    let bucket_id = 9;

    let (_h, body) = upload_and_commit(&server, bucket_id).await;
    let mmr_root = body["mmr_root"].as_str().unwrap().parse::<H256>().unwrap();
    let start_seq = body["start_seq"].as_u64().unwrap();
    let sig = expect_sr25519(decode_provider_signature(
        body["provider_signature"].as_str().unwrap(),
    ));
    let encoded = CommitmentPayload::new(
        bucket_id,
        Commitment {
            mmr_root,
            start_seq,
            leaf_count: 0,
        },
    )
    .encode();

    let bob = sr25519::Pair::from_string("//Bob", None).unwrap().public();
    assert!(
        !sr25519::Pair::verify(&sig, &encoded, &bob),
        "Alice's signature wrongly verifies under Bob's key"
    );
}

#[tokio::test]
async fn commit_signs_with_configured_ed25519_scheme() {
    // A node started with --key-scheme ed25519 must emit Ed25519-tagged
    // MultiSignatures that verify under the ed25519 key derived from the
    // same seed — the full multi-scheme wire path.
    use sp_core::ed25519;

    let server = TestServer::new_with_scheme(KeyScheme::Ed25519).await;
    let bucket_id = 11;

    let (_h, body) = upload_and_commit(&server, bucket_id).await;
    let mmr_root = body["mmr_root"].as_str().unwrap().parse::<H256>().unwrap();
    let start_seq = body["start_seq"].as_u64().unwrap();
    let leaf_count = body["leaf_count"].as_u64().unwrap();

    let sig = match decode_provider_signature(body["provider_signature"].as_str().unwrap()) {
        sp_runtime::MultiSignature::Ed25519(sig) => sig,
        other => panic!("expected an Ed25519 signature, got {other:?}"),
    };

    let payload = CommitmentPayload::new(
        bucket_id,
        Commitment {
            mmr_root,
            start_seq,
            leaf_count,
        },
    );
    let alice_ed = ed25519::Pair::from_string(common::PROVIDER_SEED, None)
        .unwrap()
        .public();
    assert!(
        ed25519::Pair::verify(&sig, payload.encode(), &alice_ed),
        "Ed25519 signature did not verify under the ed25519 //Alice key"
    );
}

#[tokio::test]
async fn commit_returns_503_when_no_signing_key_configured() {
    // The pre-fix behaviour silently returned 64 zero bytes here. Post-fix,
    // the handler must refuse with 503 Service Unavailable so callers do not
    // mistake a placeholder for a real provider commitment.
    let server = TestServer::new_unsigned().await;

    let data = b"chunk-without-key";
    let hash = storage_primitives::hash_leaf(data);
    let hash_hex = format!("{hash:#x}");

    server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "hash": hash_hex,
            "data": BASE64.encode(data),
            "children": null,
        }))
        .send()
        .await
        .unwrap();

    let resp = server
        .client
        .post(server.url("/commit"))
        .json(&json!({ "bucket_id": 1, "data_roots": [hash_hex] }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "signing_unavailable");
}

#[tokio::test]
async fn commitment_endpoint_returns_503_when_no_signing_key() {
    // GET /commitment also signs the response — it must also refuse rather
    // than emit zero bytes.
    let server = TestServer::new_unsigned().await;

    // Seed the bucket via storage so the bucket-lookup gate passes and the
    // handler actually reaches the signing step. Calling /commit on the
    // unsigned server returns 503 but still mutates storage, which is enough
    // to make /commitment reach state.sign(...).
    let data = b"chunk-for-commitment-503";
    let hash = storage_primitives::hash_leaf(data);
    let hash_hex = format!("{hash:#x}");
    server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "hash": hash_hex,
            "data": BASE64.encode(data),
            "children": null,
        }))
        .send()
        .await
        .unwrap();
    server
        .client
        .post(server.url("/commit"))
        .json(&json!({ "bucket_id": 1, "data_roots": [hash_hex] }))
        .send()
        .await
        .unwrap();

    let resp = server
        .client
        .get(server.url("/commitment?bucket_id=1"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "signing_unavailable");
}

#[tokio::test]
async fn commitment_endpoint_returns_503_when_registration_not_published() {
    // A signing key alone is not enough: without a published on-chain
    // registration, the pallet has no key to verify against, so signing
    // must refuse rather than emit a signature that can never verify.
    let server = TestServer::new_unregistered().await;

    // Seed the bucket via storage so the bucket-lookup gate passes and the
    // handler actually reaches the signing step. Calling /commit reaches
    // sign() and returns 503, but still mutates storage, which is enough
    // to make /commitment reach state.sign(...) too.
    let data = b"chunk-for-commitment-unregistered";
    let hash = storage_primitives::hash_leaf(data);
    let hash_hex = format!("{hash:#x}");
    server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "hash": hash_hex,
            "data": BASE64.encode(data),
            "children": null,
        }))
        .send()
        .await
        .unwrap();
    server
        .client
        .post(server.url("/commit"))
        .json(&json!({ "bucket_id": 1, "data_roots": [hash_hex] }))
        .send()
        .await
        .unwrap();

    let resp = server
        .client
        .get(server.url("/commitment?bucket_id=1"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "provider_info_unavailable");
}

#[tokio::test]
async fn delete_endpoint_returns_503_when_no_signing_key() {
    let server = TestServer::new_unsigned().await;

    // Seed and commit so the delete handler can reach its sign() call.
    let data = b"chunk-for-delete-503";
    let hash = storage_primitives::hash_leaf(data);
    let hash_hex = format!("{hash:#x}");
    server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "hash": hash_hex,
            "data": BASE64.encode(data),
            "children": null,
        }))
        .send()
        .await
        .unwrap();
    server
        .client
        .post(server.url("/commit"))
        .json(&json!({ "bucket_id": 1, "data_roots": [hash_hex] }))
        .send()
        .await
        .unwrap();

    let resp = server
        .client
        .post(server.url("/delete"))
        .json(&json!({
            "bucket_id": 1,
            "new_start_seq": 1,
            "admin_signature": "0x00",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "signing_unavailable");
}

// ─────────────────────────────────────────────────────────────────────────────
// Stats endpoint
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_stats_endpoint_empty() {
    let server = TestServer::new().await;

    let resp = server
        .client
        .get(server.url("/stats"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["total_buckets"], 0);
    assert_eq!(body["total_nodes"], 0);
    assert_eq!(body["total_bytes"], 0);
    assert!(body.get("buckets").is_none());
}

#[tokio::test]
async fn test_stats_endpoint() {
    let server = TestServer::new().await;

    // Upload data so stats are non-zero
    upload_and_commit(&server, 1).await;

    let resp = server
        .client
        .get(server.url("/stats"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["total_buckets"], 1);
    // upload_and_commit stores one 25-byte chunk.
    assert_eq!(body["total_nodes"], 1);
    assert_eq!(body["total_bytes"], 25);
    assert!(body.get("buckets").is_none());
}

// ─────────────────────────────────────────────────────────────────────────────
// Chunk proof endpoint
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_chunk_proof_endpoint() {
    let server = TestServer::new().await;
    let (hash_hex, _body) = upload_and_commit(&server, 1).await;

    let resp = server
        .client
        .get(server.url(&format!(
            "/chunk_proof?bucket_id=1&data_root={hash_hex}&chunk_index=0"
        )))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let body: Value = resp.json().await.unwrap();
    assert!(body["chunk_hash"].is_string());
    assert!(body["chunk_data"].is_string()); // base64
    assert!(body["proof"].is_array());
}

#[tokio::test]
async fn test_chunk_proof_past_the_last_chunk_is_out_of_range() {
    let server = TestServer::new().await;
    let (hash_hex, _body) = upload_and_commit(&server, 1).await;

    let resp = server
        .client
        .get(server.url(&format!(
            "/chunk_proof?bucket_id=1&data_root={hash_hex}&chunk_index=1"
        )))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "chunk_index_out_of_range");
    assert_eq!(body["details"]["chunk_index"], 1);
    assert_eq!(body["details"]["chunk_count"], 1);
}

#[tokio::test]
async fn test_chunk_proof_invalid_root() {
    let server = TestServer::new().await;

    let fake_root = "0x0000000000000000000000000000000000000000000000000000000000000001";
    let resp = server
        .client
        .get(server.url(&format!(
            "/chunk_proof?bucket_id=1&data_root={fake_root}&chunk_index=0"
        )))
        .send()
        .await
        .unwrap();

    assert!(resp.status().is_client_error() || resp.status().is_server_error());
}

// Uploads a tree over three chunks and checks every chunk proof against the
// data root. A three-chunk tree is not a power of two, so the left/right split
// at the root is uneven. The first two chunks are full and the last is
// partial, the only shape `commit` accepts.
#[tokio::test]
async fn test_chunk_proofs_verify_for_every_chunk_of_an_uneven_tree() {
    let server = TestServer::new().await;

    let chunk_size = storage_primitives::DEFAULT_CHUNK_SIZE as usize;
    let chunks: Vec<Vec<u8>> = vec![
        vec![b'a'; chunk_size],
        vec![b'b'; chunk_size],
        vec![b'c'; 1000],
    ];
    let chunk_refs: Vec<&[u8]> = chunks.iter().map(Vec::as_slice).collect();
    let (root, leaves) = upload_chunk_tree(&server, &chunk_refs).await;

    let root_hex = format!("{root:#x}");
    let commit = server
        .client
        .request_bucket(Method::POST, server.url("/commit"), 1)
        .json(&json!({ "bucket_id": 1, "data_roots": [root_hex] }))
        .send()
        .await
        .unwrap();
    assert_eq!(commit.status(), StatusCode::OK);

    for (index, chunk) in chunks.iter().enumerate() {
        let resp = server
            .client
            .get(server.url(&format!(
                "/chunk_proof?bucket_id=1&data_root={root_hex}&chunk_index={index}"
            )))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.unwrap();

        let chunk_data = BASE64.decode(body["chunk_data"].as_str().unwrap()).unwrap();
        assert_eq!(
            chunk_data.as_slice(),
            chunk.as_slice(),
            "chunk {index} data"
        );

        let chunk_hash: H256 = body["chunk_hash"].as_str().unwrap().parse().unwrap();
        assert_eq!(chunk_hash, leaves[index]);

        let siblings: Vec<H256> = body["proof"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().parse().unwrap())
            .collect();
        assert!(
            storage_primitives::verify_merkle_proof(chunk_hash, index as u64, 3, &siblings, &root),
            "chunk {index} proof did not verify against the data root"
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// MMR peaks and subtree
// ─────────────────────────────────────────────────────────────────────────────

/// The signed commitment from a `/commit` response.
fn commitment_of(commit: &Value) -> Commitment {
    Commitment {
        mmr_root: commit["mmr_root"].as_str().unwrap().parse().unwrap(),
        start_seq: commit["start_seq"].as_u64().unwrap(),
        leaf_count: commit["leaf_count"].as_u64().unwrap(),
    }
}

/// `/mmr_proof` query for `leaf_index` in `commitment`.
fn mmr_proof_url(server: &TestServer, leaf_index: u64, commitment: &Commitment) -> String {
    server.url(&format!(
        "/mmr_proof?bucket_id=1&leaf_index={leaf_index}&mmr_root={:#x}&start_seq={}&leaf_count={}",
        commitment.mmr_root, commitment.start_seq, commitment.leaf_count
    ))
}

#[tokio::test]
async fn test_mmr_proof_endpoint() {
    let server = TestServer::new().await;
    upload_and_commit(&server, 1).await;
    let (_, commit) = upload_and_commit(&server, 1).await;
    let commitment = commitment_of(&commit);

    let resp = server
        .client
        .get(mmr_proof_url(&server, 1, &commitment))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let proof: storage_primitives::MmrProof = resp.json().await.unwrap();
    assert!(!proof.items.is_empty());
    assert!(storage_primitives::verify_mmr_proof(proof, 1, &commitment));
}

#[tokio::test]
async fn test_mmr_proof_for_an_older_commitment() {
    let server = TestServer::new().await;
    let (_, first) = upload_and_commit(&server, 1).await;
    let older = commitment_of(&first);
    // A later commit moves the bucket's MMR past the older commitment.
    upload_and_commit(&server, 1).await;

    let resp = server
        .client
        .get(mmr_proof_url(&server, 0, &older))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let proof: storage_primitives::MmrProof = resp.json().await.unwrap();
    assert!(storage_primitives::verify_mmr_proof(proof, 0, &older));
}

#[tokio::test]
async fn test_mmr_proof_rejects_a_missing_or_malformed_commitment() {
    let server = TestServer::new().await;
    upload_and_commit(&server, 1).await;

    for query in [
        "bucket_id=1&leaf_index=0",
        "bucket_id=1&leaf_index=0&start_seq=0&leaf_count=1",
        "bucket_id=1&leaf_index=0&mmr_root=0xzz&start_seq=0&leaf_count=1",
    ] {
        let resp = server
            .client
            .get(server.url(&format!("/mmr_proof?{query}")))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{query}");
    }
}

#[tokio::test]
async fn test_mmr_proof_for_a_commitment_the_node_cannot_rebuild() {
    let server = TestServer::new().await;
    let (_, commit) = upload_and_commit(&server, 1).await;
    let commitment = commitment_of(&commit);

    let wrong_root = Commitment {
        mmr_root: H256::repeat_byte(0x11),
        ..commitment
    };
    let past_local_leaves = Commitment {
        leaf_count: commitment.leaf_count + 1,
        ..commitment
    };
    // (leaf_index, commitment, error code): a wrong root, a range past
    // the local leaves, and a leaf_index outside the commitment.
    for (leaf_index, unknown, error) in [
        (0, wrong_root, "commitment_not_reproducible"),
        (0, past_local_leaves, "leaves_not_held"),
        (
            commitment.leaf_count,
            commitment,
            "commitment_not_reproducible",
        ),
    ] {
        let resp = server
            .client
            .get(mmr_proof_url(&server, leaf_index, &unknown))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error"], error);
        if error == "leaves_not_held" {
            assert_eq!(
                body["details"]["local_end"],
                commitment.start_seq + commitment.leaf_count
            );
        }
    }
}

#[tokio::test]
async fn test_mmr_peaks_endpoint() {
    let server = TestServer::new().await;
    upload_and_commit(&server, 1).await;

    let resp = server
        .client
        .get(server.url("/mmr_peaks?bucket_id=1"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let body: Value = resp.json().await.unwrap();
    assert!(body["mmr_root"].is_string());
    let peaks = body["peaks"].as_array().unwrap();
    assert!(!peaks.is_empty());
}

#[tokio::test]
async fn test_mmr_peaks_nonexistent_bucket() {
    let server = TestServer::new().await;

    let resp = server
        .client
        .get(server.url("/mmr_peaks?bucket_id=999"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "bucket_not_found");
}

// ─────────────────────────────────────────────────────────────────────────────
// Fetch nodes
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_fetch_nodes_endpoint() {
    let server = TestServer::new().await;

    let data = b"fetch-nodes-test-data";
    let hash = storage_primitives::hash_leaf(data);
    let hash_hex = format!("{hash:#x}");

    server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "hash": hash_hex,
            "data": BASE64.encode(data),
            "children": null,
        }))
        .send()
        .await
        .unwrap();

    let resp = server
        .client
        .post(server.url("/fetch_nodes"))
        .json(&json!({
            "bucket_id": 1,
            "hashes": [hash_hex],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let body: Value = resp.json().await.unwrap();
    let nodes = body["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["hash"], hash_hex);
    // data should be base64-encoded original data
    let decoded = BASE64.decode(nodes[0]["data"].as_str().unwrap()).unwrap();
    assert_eq!(decoded, data);
}

#[tokio::test]
async fn test_fetch_nodes_unknown_hashes() {
    let server = TestServer::new().await;
    upload_and_commit(&server, 1).await;

    let fake = "0x0000000000000000000000000000000000000000000000000000000000000042";
    let resp = server
        .client
        .post(server.url("/fetch_nodes"))
        .json(&json!({
            "bucket_id": 1,
            "hashes": [fake],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let body: Value = resp.json().await.unwrap();
    let nodes = body["nodes"].as_array().unwrap();
    assert!(nodes.is_empty());
}

#[tokio::test]
async fn test_hash_keyed_reads_reject_a_bucket_the_provider_does_not_store() {
    let server = TestServer::new().await;
    let (hash_hex, _body) = upload_and_commit(&server, 1).await;

    for request in [
        server
            .client
            .get(server.url(&format!("/node?bucket_id=2&hash={hash_hex}"))),
        server.client.get(server.url(&format!(
            "/read?bucket_id=2&data_root={hash_hex}&offset=0&length=100"
        ))),
        server.client.get(server.url(&format!(
            "/chunk_proof?bucket_id=2&data_root={hash_hex}&chunk_index=0"
        ))),
        server
            .client
            .post(server.url("/fetch_nodes"))
            .json(&json!({ "bucket_id": 2, "hashes": [hash_hex] })),
    ] {
        let resp = request.send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(
            body["error"], "bucket_not_found",
            "the provider stores this hash only under bucket 1, so a read that names \
             bucket 2 must fail before backends store buckets separately"
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Replica sync status endpoints
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_historical_roots_endpoint() {
    let server = TestServer::new().await;
    upload_and_commit(&server, 1).await;

    let resp = server
        .client
        .get(server.url("/replica/historical_roots?bucket_id=1"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["bucket_id"], 1);
    // current_root should be a non-zero hash
    let current_root = body["current_root"].as_str().unwrap();
    assert_ne!(
        current_root,
        "0x0000000000000000000000000000000000000000000000000000000000000000"
    );
    // historical_roots is an array of 6 empty strings (provider doesn't track them)
    let hist = body["historical_roots"].as_array().unwrap();
    assert_eq!(hist.len(), 6);
}

#[tokio::test]
async fn test_replica_sync_status_endpoint() {
    let server = TestServer::new().await;
    upload_and_commit(&server, 1).await;

    let resp = server
        .client
        .get(server.url("/replica/sync_status?bucket_id=1"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["bucket_id"], 1);
    assert!(body["local_mmr_root"].is_string());
    assert!(body["local_leaf_count"].as_u64().unwrap() > 0);
    assert_eq!(body["syncing"], false);
}

// ─────────────────────────────────────────────────────────────────────────────
// Delete refusals: frozen buckets and unreadable chain state
// ─────────────────────────────────────────────────────────────────────────────

/// Scripted chain truth for the `/delete` refusal tests.
struct StubFrozenCheck {
    frozen: bool,
    fail: bool,
}

#[async_trait::async_trait]
impl provider_http::FrozenBucketCheck for StubFrozenCheck {
    async fn is_frozen(&self, _bucket_id: u64) -> Result<bool, provider_types::ChainClientError> {
        if self.fail {
            return Err(provider_types::ChainClientError::Query {
                what: "bucket",
                reason: "chain down".into(),
            });
        }
        Ok(self.frozen)
    }
}

/// Hex of a well-formed SCALE `MultiSignature`, built from the typed value
/// rather than a hand-assembled byte string.
fn valid_sig_hex() -> String {
    let sig: sp_runtime::MultiSignature = sp_core::sr25519::Signature::from([0u8; 64]).into();
    array_bytes::bytes2hex("0x", codec::Encode::encode(&sig))
}

/// `/delete/confirm` body for `new_start_seq` with `admin`'s real signature
/// over the deletion payload of `bucket_id`.
fn receipt_body(
    admin: &sr25519::Pair,
    bucket_id: u64,
    mmr_root: &str,
    new_start_seq: u64,
) -> Value {
    let root = H256::from_slice(&array_bytes::hex2bytes(mmr_root).unwrap());
    let payload = CommitmentPayload::new(
        bucket_id,
        Commitment {
            mmr_root: root,
            start_seq: new_start_seq,
            leaf_count: 0,
        },
    );
    let signature: sp_runtime::MultiSignature = admin.sign(&payload.encode()).into();
    json!({
        "bucket_id": bucket_id,
        "mmr_root": mmr_root,
        "new_start_seq": new_start_seq,
        "admin": array_bytes::bytes2hex("0x", admin.public().0),
        "signature": array_bytes::bytes2hex("0x", signature.encode()),
    })
}

/// `receipt_body` for the prune `prune_one_chunk` made.
fn signed_confirm_body(admin: &sr25519::Pair, mmr_root: &str) -> Value {
    receipt_body(admin, 1, mmr_root, 1)
}

async fn confirm_deletion(server: &TestServer, body: &Value) -> reqwest::Response {
    server
        .client
        .post(server.url("/delete/confirm"))
        .json(body)
        .send()
        .await
        .unwrap()
}

/// Upload and commit one chunk to bucket 1, prune it, and return the
/// post-prune MMR root.
async fn prune_one_chunk(server: &TestServer) -> String {
    let data = b"chunk-to-confirm-deletion";
    let hash = storage_primitives::hash_leaf(data);
    let hash_hex = format!("{hash:#x}");
    server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "hash": hash_hex,
            "data": BASE64.encode(data),
            "children": null,
        }))
        .send()
        .await
        .unwrap();
    server
        .client
        .post(server.url("/commit"))
        .json(&json!({ "bucket_id": 1, "data_roots": [hash_hex] }))
        .send()
        .await
        .unwrap();
    let resp = server
        .client
        .post(server.url("/delete"))
        .json(&json!({ "bucket_id": 1, "new_start_seq": 1 }))
        .send()
        .await
        .unwrap();
    let body: Value = resp.json().await.unwrap();
    body["mmr_root"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn test_delete_on_frozen_bucket_is_forbidden() {
    let server = TestServer::start(|deps| {
        ProviderState::with_seed(deps, common::PROVIDER_SEED)
            .expect("valid SURI")
            .with_frozen_check(Some(std::sync::Arc::new(StubFrozenCheck {
                frozen: true,
                fail: false,
            })))
    })
    .await;

    let resp = server
        .client
        .post(server.url("/delete"))
        .json(&json!({ "bucket_id": 1, "new_start_seq": 1, "nonce": 0u64 }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "bucket_frozen");
}

#[tokio::test]
async fn test_delete_fails_closed_when_chain_unreadable() {
    let server = TestServer::start(|deps| {
        ProviderState::with_seed(deps, common::PROVIDER_SEED)
            .expect("valid SURI")
            .with_frozen_check(Some(std::sync::Arc::new(StubFrozenCheck {
                frozen: false,
                fail: true,
            })))
    })
    .await;

    let resp = server
        .client
        .post(server.url("/delete"))
        .json(&json!({ "bucket_id": 1, "new_start_seq": 1, "nonce": 0u64 }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "chain_state_unavailable");
}

#[tokio::test]
async fn test_delete_confirm_stores_a_signed_receipt() {
    let server = TestServer::new().await;
    let mmr_root = prune_one_chunk(&server).await;

    let body = signed_confirm_body(&common::test_member_pair(), &mmr_root);
    let resp = confirm_deletion(&server, &body).await;

    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["stored"], true);
}

#[tokio::test]
async fn test_delete_confirm_rejects_a_forged_receipt() {
    let server = TestServer::new().await;
    let mmr_root = prune_one_chunk(&server).await;
    let admin = common::test_member_pair();

    // Right admin, but the signature does not verify.
    let mut forged = signed_confirm_body(&admin, &mmr_root);
    forged["signature"] = json!(valid_sig_hex());
    let resp = confirm_deletion(&server, &forged).await;

    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "invalid_signature");

    // Nothing was stored: a correctly signed receipt still attaches.
    let resp = confirm_deletion(&server, &signed_confirm_body(&admin, &mmr_root)).await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_delete_confirm_rejects_a_receipt_for_another_admin() {
    let server = TestServer::new().await;
    let mmr_root = prune_one_chunk(&server).await;
    // Validly signed, but by an account other than the request signer.
    let other = sr25519::Pair::from_seed(&[9u8; 32]);

    let resp = confirm_deletion(&server, &signed_confirm_body(&other, &mmr_root)).await;

    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "not_authorized");
}

#[tokio::test]
async fn test_delete_confirm_rejects_a_signature_scheme_the_admin_cannot_have() {
    let server = TestServer::new().await;
    let mmr_root = prune_one_chunk(&server).await;
    let mut body = signed_confirm_body(&common::test_member_pair(), &mmr_root);
    let ecdsa: sp_runtime::MultiSignature = sp_core::ecdsa::Signature::from_raw([1u8; 65]).into();
    body["signature"] = json!(array_bytes::bytes2hex("0x", Encode::encode(&ecdsa)));

    let resp = confirm_deletion(&server, &body).await;

    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "invalid_signature");
}

#[tokio::test]
async fn test_delete_confirm_rejects_a_forged_replacement() {
    let server = TestServer::new().await;
    let mmr_root = prune_one_chunk(&server).await;
    let admin = common::test_member_pair();
    let resp = confirm_deletion(&server, &signed_confirm_body(&admin, &mmr_root)).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let mut forged = signed_confirm_body(&admin, &mmr_root);
    forged["signature"] = json!(valid_sig_hex());
    let resp = confirm_deletion(&server, &forged).await;

    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "invalid_signature");
}

#[tokio::test]
async fn test_delete_confirm_rejects_undecodable_signature() {
    let server = TestServer::new().await;
    // Valid hex, but not a SCALE MultiSignature: rejected at the
    // boundary (400) instead of failing years later at defense time.
    let resp = server
        .client
        .post(server.url("/delete/confirm"))
        .json(&json!({
            "bucket_id": 1,
            "mmr_root": array_bytes::bytes2hex("0x", &[0u8; 32][..]),
            "new_start_seq": 1,
            "admin": array_bytes::bytes2hex("0x", &[7u8; 32][..]),
            "signature": "0x0102",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "invalid_signature");
}

#[tokio::test]
async fn test_delete_confirm_rejects_a_receipt_over_another_root() {
    let server = TestServer::new().await;
    let mmr_root = prune_one_chunk(&server).await;
    let admin = common::test_member_pair();
    let wrong_root = array_bytes::bytes2hex("0x", &[9u8; 32][..]);

    // Validly signed, but over a root the provider did not return from /delete.
    let resp = confirm_deletion(&server, &receipt_body(&admin, 1, &wrong_root, 1)).await;

    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "mmr_root_mismatch");
    assert_eq!(body["details"]["expected"], mmr_root);
    assert_eq!(body["details"]["actual"], wrong_root);

    // Nothing was stored: the receipt over the returned root still attaches.
    let resp = confirm_deletion(&server, &signed_confirm_body(&admin, &mmr_root)).await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_delete_confirm_rejects_a_new_start_seq_no_prune_ended_at() {
    let server = TestServer::new().await;
    let mmr_root = prune_one_chunk(&server).await;

    // The prune advanced start_seq to 1; a receipt for 5 matches no range.
    let body = receipt_body(&common::test_member_pair(), 1, &mmr_root, 5);
    let resp = confirm_deletion(&server, &body).await;

    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "invalid_start_seq");
}

#[tokio::test]
async fn test_delete_confirm_rejects_unknown_range() {
    let server = TestServer::new().await;
    // No prune happened: nothing to confirm.
    let body = receipt_body(
        &common::test_member_pair(),
        1,
        &array_bytes::bytes2hex("0x", &[0u8; 32][..]),
        5,
    );
    let resp = confirm_deletion(&server, &body).await;
    // Bucket 1 does not even exist locally yet.
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

// ─────────────────────────────────────────────────────────────────────────────
// Delete happy path
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_delete_happy_path() {
    let server = TestServer::new().await;

    // Commit two data roots
    let data1 = b"chunk-for-delete-1";
    let hash1 = storage_primitives::hash_leaf(data1);
    let hash1_hex = format!("{hash1:#x}");

    let data2 = b"chunk-for-delete-2";
    let hash2 = storage_primitives::hash_leaf(data2);
    let hash2_hex = format!("{hash2:#x}");

    for (hash_hex, data) in [(&hash1_hex, &data1[..]), (&hash2_hex, &data2[..])] {
        server
            .client
            .put(server.url("/node"))
            .json(&json!({
                "bucket_id": 1,
                "hash": hash_hex,
                "data": BASE64.encode(data),
                "children": null,
            }))
            .send()
            .await
            .unwrap();
    }

    server
        .client
        .post(server.url("/commit"))
        .json(&json!({
            "bucket_id": 1,
            "data_roots": [hash1_hex, hash2_hex],
        }))
        .send()
        .await
        .unwrap();

    // Delete with new_start_seq=1 (removes first leaf)
    let resp = server
        .client
        .post(server.url("/delete"))
        .json(&json!({
            "bucket_id": 1,
            "new_start_seq": 1,
            "admin_signature": "0x00",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["start_seq"], 1);
    assert_eq!(body["leaf_count"], 1);

    // The deletion proof is the one signing path with no consumer in this
    // repo, so nothing else would catch it regressing. Verify it like the
    // /commit proofs: a real signature, in the SCALE MultiSignature wire
    // format, over the *post-delete* commitment. A zero placeholder or a
    // raw untagged signature both pass a `starts_with("0x")` check.
    let mmr_root = body["mmr_root"].as_str().unwrap().parse::<H256>().unwrap();
    let sig = expect_sr25519(decode_provider_signature(
        body["provider_signature"].as_str().unwrap(),
    ));
    assert_ne!(sig.0, [0u8; 64], "delete returned a zeroed placeholder");

    let payload = CommitmentPayload::new(
        1,
        Commitment {
            mmr_root,
            start_seq: 1,
            leaf_count: 1,
        },
    );
    assert!(
        sr25519::Pair::verify(&sig, payload.encode(), &alice_public()),
        "delete proof did not verify against //Alice over the post-delete commitment"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Error path tests: invalid hex, invalid base64, missing data
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_get_node_invalid_hex() {
    let server = TestServer::new().await;

    let resp = server
        .client
        .get(server.url("/node?bucket_id=1&hash=not_hex_at_all"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "invalid_hash");
}

#[tokio::test]
async fn test_get_node_hash_of_wrong_length() {
    let server = TestServer::new().await;

    let resp = server
        .client
        .get(server.url("/node?bucket_id=1&hash=0x01"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "invalid_hash");
}

#[tokio::test]
async fn test_get_node_not_found() {
    let server = TestServer::new().await;
    upload_and_commit(&server, 1).await;

    let valid_but_absent = "0x0000000000000000000000000000000000000000000000000000000000000099";
    let resp = server
        .client
        .get(server.url(&format!("/node?bucket_id=1&hash={valid_but_absent}")))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "not_found");
}

#[tokio::test]
async fn test_upload_node_invalid_base64() {
    let server = TestServer::new().await;

    let hash = "0x0000000000000000000000000000000000000000000000000000000000000001";
    let resp = server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "hash": hash,
            "data": "!!!not_base64!!!",
            "children": null
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "serialization_error");
}

#[tokio::test]
async fn test_upload_node_invalid_hex_children() {
    let server = TestServer::new().await;

    let resp = server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "hash": format!("{:#x}", H256::zero()),
            "children": ["zzz_invalid_hex"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "invalid_hash");
}

#[tokio::test]
async fn test_commit_invalid_hex_data_root() {
    let server = TestServer::new().await;

    let resp = server
        .client
        .post(server.url("/commit"))
        .json(&json!({
            "bucket_id": 1,
            "data_roots": ["not_hex"],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "invalid_hash");
}

#[tokio::test]
async fn test_commit_without_signing_key() {
    let server = TestServer::new_unsigned().await;

    // Upload a valid node first (upload doesn't need signing)
    let data = b"commit-no-key";
    let hash = storage_primitives::hash_leaf(data);
    let hash_hex = format!("{hash:#x}");

    server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "hash": hash_hex,
            "data": BASE64.encode(data),
            "children": null,
        }))
        .send()
        .await
        .unwrap();

    let resp = server
        .client
        .post(server.url("/commit"))
        .json(&json!({
            "bucket_id": 1,
            "data_roots": [hash_hex],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);

    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "signing_unavailable");
}

#[tokio::test]
async fn test_read_chunks_invalid_hex() {
    let server = TestServer::new().await;

    let resp = server
        .client
        .get(server.url("/read?bucket_id=1&data_root=not_hex&offset=0&length=100"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "invalid_hash");
}

/// Upload a data root of two 8-byte chunks and a shorter last one to bucket
/// 1. Returns the root and the chunk hashes.
async fn upload_three_chunks(server: &TestServer) -> (H256, Vec<H256>) {
    // Two 8-byte chunks and a shorter last one.
    upload_chunk_tree(server, &[&b"chunk-01"[..], &b"chunk-02"[..], &b"end"[..]]).await
}

/// Upload `chunks` and the internal nodes of their canonical tree to bucket
/// 1, children before parents. Returns the root and the chunk hashes.
async fn upload_chunk_tree(server: &TestServer, chunks: &[&[u8]]) -> (H256, Vec<H256>) {
    let leaves: Vec<H256> = chunks
        .iter()
        .map(|c| storage_primitives::hash_leaf(c))
        .collect();
    let (root, internal) = storage_primitives::merkle_tree(&leaves);
    let chunk_nodes = chunks
        .iter()
        .zip(&leaves)
        .map(|(chunk, hash)| (*hash, json!(BASE64.encode(chunk)), Value::Null));
    let internal_nodes = internal.iter().map(|n| {
        (
            n.hash,
            Value::Null,
            json!([format!("{:#x}", n.left), format!("{:#x}", n.right)]),
        )
    });
    for (hash, data, children) in chunk_nodes.chain(internal_nodes) {
        let resp = server
            .client
            .request_bucket(Method::PUT, server.url("/node"), 1)
            .json(&json!({
                "bucket_id": 1,
                "hash": format!("{hash:#x}"),
                "data": data,
                "children": children,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }
    (root, leaves)
}

/// `/read` returns the whole chunks that cover a byte range, the index of
/// the first one and the chunk count of the whole data root. The chunk size
/// is the size of the root's first chunk. A range past the end returns no
/// chunks.
#[tokio::test]
async fn test_read_chunks_maps_bytes_to_chunks() {
    let server = TestServer::new().await;
    let (root, leaves) = upload_three_chunks(&server).await;

    for (query, start, expected) in [
        ("offset=8&length=8", 1, vec![leaves[1]]),
        ("offset=9&length=100", 1, vec![leaves[1], leaves[2]]),
        ("offset=0&length=0", 0, vec![]),
        (
            &*format!("offset={}&length={}", u64::MAX, u64::MAX),
            u64::MAX / 8,
            vec![],
        ),
    ] {
        let resp = server
            .client
            .get(server.url(&format!("/read?bucket_id=1&data_root={root:#x}&{query}")))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{query}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["chunk_count"], 3, "{query}");
        assert_eq!(body["start_chunk"], start, "{query}");
        let hashes: Vec<H256> = body["chunks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| serde_json::from_value(c["hash"].clone()).unwrap())
            .collect();
        assert_eq!(hashes, expected, "{query}");
    }
}

/// A provider's own read limits cut the response: by chunk count, and by
/// bytes before the chunk that would pass them.
#[tokio::test]
async fn test_read_chunks_respects_configured_limits() {
    for (limits, expected) in [((u64::MAX, 2), 2), ((12, u64::MAX), 1)] {
        let server = TestServer::start(|deps| {
            ProviderState::with_seed(deps, common::PROVIDER_SEED)
                .unwrap()
                .with_read_limits(provider_http::ReadLimits {
                    max_bytes: limits.0,
                    max_chunks: limits.1,
                })
        })
        .await;
        let (root, _) = upload_three_chunks(&server).await;
        let resp = server
            .client
            .get(server.url(&format!(
                "/read?bucket_id=1&data_root={root:#x}&offset=0&length=100"
            )))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(
            body["chunks"].as_array().unwrap().len(),
            expected,
            "{limits:?}"
        );
        assert_eq!(body["chunk_count"], 3);
    }
}

/// A tree of 1-byte chunks gets no help from the byte limit: `/read` stops
/// at the default chunk limit.
#[tokio::test]
async fn test_read_chunks_stops_at_the_chunk_limit() {
    let server = TestServer::new().await;
    let put = |body: Value| server.client.put(server.url("/node")).json(&body).send();
    let byte = storage_primitives::hash_leaf(&[7]);
    let resp = put(json!({
        "bucket_id": 1,
        "hash": format!("{byte:#x}"),
        "data": BASE64.encode([7u8]),
        "children": null
    }))
    .await
    .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    // Each level repeats the node below as both children: 2^11 chunks.
    let mut root = byte;
    for _ in 0..11 {
        let parent = storage_primitives::hash_children(root, root);
        let resp = put(json!({
            "bucket_id": 1,
            "hash": format!("{parent:#x}"),
            "children": [format!("{root:#x}"), format!("{root:#x}")]
        }))
        .await
        .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        root = parent;
    }

    let resp = server
        .client
        .get(server.url(&format!(
            "/read?bucket_id=1&data_root={root:#x}&offset=0&length=2048"
        )))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["chunk_count"], 2048);
    assert_eq!(
        body["chunks"].as_array().unwrap().len() as u64,
        provider_http::ReadLimits::DEFAULT_MAX_CHUNKS
    );
}

#[tokio::test]
async fn test_read_chunks_nonexistent_root() {
    let server = TestServer::new().await;
    upload_and_commit(&server, 1).await;

    let valid_hex = "0x0000000000000000000000000000000000000000000000000000000000000001";
    let resp = server
        .client
        .get(server.url(&format!(
            "/read?bucket_id=1&data_root={valid_hex}&offset=0&length=100"
        )))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "not_found");
}

#[tokio::test]
async fn test_chunk_proof_invalid_hex() {
    let server = TestServer::new().await;

    let resp = server
        .client
        .get(server.url("/chunk_proof?bucket_id=1&data_root=not_hex&chunk_index=0"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "invalid_hash");
}
