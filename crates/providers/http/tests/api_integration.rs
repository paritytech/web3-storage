// SPDX-License-Identifier: Apache-2.0

//! Integration tests for the provider node HTTP API.
//!
//! These tests spin up a real HTTP server and test the full request/response cycle.

mod common;
mod server;

use axum::http::StatusCode;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use codec::Encode;
use provider_http::ProviderState;
use provider_types::KeyScheme;
use reqwest::Method;
use serde_json::{json, Value};
use sp_core::crypto::Ss58Codec;
use sp_core::{sr25519, Pair, H256};
use storage_primitives::mmr::{append, bag_peaks, MmrLeaf, LEAF_VERSION};
use storage_primitives::{AgreementId, Commitment, CommitmentPayload, DEFAULT_CHUNK_SIZE};

use server::TestServer;

/// The test node's agreement id on every bucket.
const AGREEMENT_ID: u32 = 0;

/// Body of `POST /commit` of `data_roots` on `base`.
fn commit_body(bucket_id: u64, base: &Commitment, data_roots: &[&str]) -> Value {
    json!({
        "bucket_id": bucket_id,
        "agreement_id": AGREEMENT_ID,
        "leaf_version": LEAF_VERSION,
        "base": base,
        "data_roots": data_roots,
    })
}

/// Commit `leaves` (data root, data size) as a writer does: read the bucket's
/// commitment and its peaks, append the leaves, post the commit on that
/// commitment. Returns the commitment the writer computed and the response.
async fn commit(
    server: &TestServer,
    bucket_id: u64,
    leaves: &[(H256, u64)],
) -> (Commitment, reqwest::Response) {
    let get = |path: String| server.client.get(server.url(&path)).send();
    let base: Commitment = get(format!(
        "/commitment?bucket_id={bucket_id}&agreement_id={AGREEMENT_ID}"
    ))
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    let peaks: Value = get(format!("/mmr_peaks?bucket_id={bucket_id}"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut peaks: Vec<H256> = serde_json::from_value(peaks["peaks"].clone()).unwrap();

    let mut leaf_count = base.leaf_count;
    for &(data_root, data_size) in leaves {
        let leaf = MmrLeaf {
            leaf_version: LEAF_VERSION,
            data_root,
            data_size,
        };
        append(&mut peaks, leaf_count, &leaf).unwrap();
        leaf_count += 1;
    }
    let commitment = Commitment {
        mmr_root: bag_peaks(&peaks),
        start_seq: base.start_seq,
        leaf_count,
    };

    let roots: Vec<String> = leaves
        .iter()
        .map(|(root, _)| format!("{root:#x}"))
        .collect();
    let roots: Vec<&str> = roots.iter().map(String::as_str).collect();
    let response = server
        .client
        .request_bucket(Method::POST, server.url("/commit"), bucket_id)
        .json(&commit_body(bucket_id, &base, &roots))
        .send()
        .await
        .unwrap();
    (commitment, response)
}

impl TestServer {
    /// Signing provider (`//Alice`): endpoints that sign commitments work.
    async fn new() -> Self {
        Self::new_with_scheme(KeyScheme::Sr25519).await
    }

    /// Signing provider (`//Alice`) under the given scheme.
    async fn new_with_scheme(scheme: KeyScheme) -> Self {
        Self::start(move |deps| {
            ProviderState::with_seed_scheme(deps, server::PROVIDER_SEED, scheme)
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
            ProviderState::with_seed(deps, server::PROVIDER_SEED).expect("//Alice is a valid SURI")
        })
        .await
    }
}

/// Operators read `/health` to tell which provider release a server runs; it
/// reports the node binary's version.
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
    assert_eq!(body["version"], server::NODE_VERSION);
}

#[tokio::test]
async fn test_info_endpoint() {
    let server = TestServer::new().await;

    let response = server.client.get(server.url("/info")).send().await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let expect_provider_id = sr25519::Pair::from_string(server::PROVIDER_SEED, None)
        .expect("Invalid provider seed")
        .public()
        .to_ss58check();

    let body: Value = response.json().await.unwrap();
    assert_eq!(body["status"], "healthy");
    assert_eq!(body["version"], server::NODE_VERSION);
    assert_eq!(
        body["leaf_versions"],
        json!(storage_primitives::SUPPORTED_LEAF_VERSIONS)
    );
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
            "data": BASE64.encode(data),
            "children": null
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(upload_response.status(), StatusCode::OK);

    // The provider returns the hash it computed for the node.
    let body: Value = upload_response.json().await.unwrap();
    assert_eq!(body, json!({ "hash": hash_hex }));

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

#[tokio::test]
async fn test_commit_and_get_commitment() {
    let server = TestServer::new().await;

    // Upload a data root (leaf chunk)
    let data = b"Chunk data for commit test";
    let hash = storage_primitives::hash_leaf(data);

    server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "data": BASE64.encode(data),
            "children": null
        }))
        .send()
        .await
        .unwrap();

    // Commit
    let (commitment, commit_response) = commit(&server, 1, &[(hash, data.len() as u64)]).await;

    assert_eq!(commit_response.status(), StatusCode::OK);

    // The response contains the signatures and no commitment.
    let body: Value = commit_response.json().await.unwrap();
    assert_eq!(body.as_object().unwrap().len(), 1);
    assert_eq!(body["provider_signatures"].as_array().unwrap().len(), 1);

    // Get commitment
    let commitment_response = server
        .client
        .get(server.url("/commitment?bucket_id=1&agreement_id=0"))
        .send()
        .await
        .unwrap();

    assert_eq!(commitment_response.status(), StatusCode::OK);

    // The provider's commitment is the one the writer computed.
    let body: Value = commitment_response.json().await.unwrap();
    assert_eq!(body["bucket_id"], 1);
    assert_eq!(body["agreement_id"], 0);
    assert_eq!(body["leaf_count"], 1);
    assert_eq!(commitment_of(&body), commitment);
}

/// `POST /commit` rejects a request before it changes the bucket: an agreement
/// id that is not the node's, a leaf version the node does not write, a base
/// the node holds no MMR for, and roots that are not stored.
#[tokio::test]
async fn test_commit_rejects_invalid_requests() {
    let server = TestServer::new().await;
    let (root, current, _) = upload_and_commit(&server, 1).await;
    let missing = [H256::repeat_byte(0xaa), H256::repeat_byte(0xbb)].map(|h| format!("{h:#x}"));

    let mut unknown_agreement = commit_body(1, &current, &[&root]);
    unknown_agreement["agreement_id"] = json!(9);
    let mut unsupported_version = commit_body(1, &current, &[&root]);
    unsupported_version["leaf_version"] = json!(2);

    for (body, error, details) in [
        (
            unknown_agreement,
            "unknown_agreement",
            json!({ "bucket_id": 1, "agreement_id": 9 }),
        ),
        (
            unsupported_version,
            "unsupported_leaf_version",
            json!({ "supported": [1] }),
        ),
        (
            commit_body(
                1,
                &Commitment {
                    mmr_root: H256::repeat_byte(9),
                    start_seq: 0,
                    leaf_count: 1,
                },
                &[&root],
            ),
            "unknown_base",
            Value::Null,
        ),
        (
            commit_body(1, &current, &[&missing[0], &root, &missing[1]]),
            "root_not_found",
            json!({ "missing": missing }),
        ),
    ] {
        let response = server
            .client
            .post(server.url("/commit"))
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{error}");
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["error"], error);
        assert_eq!(body["details"], details, "{error}");
    }

    let response = server
        .client
        .get(server.url("/commitment?bucket_id=1&agreement_id=0"))
        .send()
        .await
        .unwrap();
    let body: Value = response.json().await.unwrap();
    assert_eq!(commitment_of(&body), current);
}

/// The endpoints that take an `agreement_id` reject one that is not the
/// node's agreement on the bucket.
#[tokio::test]
async fn test_signing_endpoints_reject_an_unknown_agreement() {
    let server = TestServer::new().await;
    upload_and_commit(&server, 1).await;

    for request in [
        server
            .client
            .get(server.url("/commitment?bucket_id=1&agreement_id=9")),
        server
            .client
            .get(server.url("/checkpoint-signature?bucket_id=1&agreement_id=9")),
        server
            .client
            .post(server.url("/delete"))
            .json(&json!({ "bucket_id": 1, "agreement_id": 9, "new_start_seq": 1 })),
    ] {
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["error"], "unknown_agreement");
    }
}

/// `PUT /node` accepts only a node that is the root of a canonical chunk
/// tree: no empty chunk, and no internal node whose left child is a short
/// chunk.
#[tokio::test]
async fn test_upload_rejects_an_empty_chunk_and_a_non_canonical_node() {
    let server = TestServer::new().await;
    let put = |body: Value| server.client.put(server.url("/node")).json(&body).send();

    let response = put(json!({ "bucket_id": 1, "data": "" })).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"], "empty_chunk");

    let mut children = Vec::new();
    for chunk in [b"short-left", b"shortright"] {
        let response = put(json!({ "bucket_id": 1, "data": BASE64.encode(chunk) }))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        children.push(format!("{:#x}", storage_primitives::hash_leaf(chunk)));
    }
    let response = put(json!({ "bucket_id": 1, "children": children }))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"], "non_canonical_node");
}

#[tokio::test]
async fn test_upload_internal_node_with_missing_children_fails() {
    let server = TestServer::new().await;

    let child1 = "0x0000000000000000000000000000000000000000000000000000000000000001";
    let child2 = "0x0000000000000000000000000000000000000000000000000000000000000002";

    let response = server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "children": [child1, child2]
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"], "children_missing");
    assert_eq!(body["details"]["missing"], json!([child1, child2]));
}

#[tokio::test]
async fn test_upload_internal_node_rejects_children_that_are_not_a_pair() {
    let server = TestServer::new().await;

    // The child count is checked before anything is looked up, so the
    // child does not need to exist.
    let child_hash = H256::repeat_byte(0x11);
    let child_hex = format!("{child_hash:#x}");

    let response = server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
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
        let request = server.client.put(server.url("/node")).json(&json!({
            "bucket_id": 1,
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
    for request in [
        json!({
            "bucket_id": 1,
            "data": BASE64.encode(b"unrelated bytes"),
            "children": [format!("{left:#x}"), format!("{right:#x}")],
        }),
        json!({ "bucket_id": 1 }),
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

    // The left child of an internal node is a full chunk.
    let chunks = [b'l', b'r'].map(|byte| vec![byte; DEFAULT_CHUNK_SIZE as usize]);
    let mut child_hexes = Vec::new();
    for chunk in &chunks {
        let chunk_hash = storage_primitives::hash_leaf(chunk);
        child_hexes.push(format!("{chunk_hash:#x}"));
        server
            .client
            .put(server.url("/node"))
            .json(&json!({
                "bucket_id": 1,
                "data": BASE64.encode(chunk),
            }))
            .send()
            .await
            .unwrap();
    }

    let hash = storage_primitives::hash_children(
        storage_primitives::hash_leaf(&chunks[0]),
        storage_primitives::hash_leaf(&chunks[1]),
    );
    let hash_hex = format!("{hash:#x}");

    let response = server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
            "children": child_hexes,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["hash"], hash_hex);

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
        chunk_hashes.push(hash);

        let response = server
            .client
            .put(server.url("/node"))
            .json(&json!({
                "bucket_id": 1,
                "data": BASE64.encode(chunk),
                "children": null
            }))
            .send()
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }

    // Step 2: Build a simple internal node (just use first chunk as root for simplicity)
    let data_root = chunk_hashes[0];

    // Step 3: Commit
    let (_, commit_response) = commit(&server, 1, &[(data_root, chunks[0].len() as u64)]).await;

    assert_eq!(commit_response.status(), StatusCode::OK);

    // Step 4: Read back
    let read_response = server
        .client
        .get(server.url(&format!(
            "/read?bucket_id=1&data_root={data_root:#x}&offset=0&length=100"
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

/// Upload a single chunk and commit it. Returns the chunk hash hex, the
/// commitment the writer computed and the parsed commit-response body.
async fn upload_and_commit(server: &TestServer, bucket_id: u64) -> (String, Commitment, Value) {
    let data = b"chunk-for-signature-tests";
    let hash = storage_primitives::hash_leaf(data);
    let hash_hex = format!("{hash:#x}");

    let resp = server
        .client
        .request_bucket(Method::PUT, server.url("/node"), bucket_id)
        .json(&json!({
            "bucket_id": bucket_id,
            "data": BASE64.encode(data),
            "children": null,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let (commitment, commit_resp) = commit(server, bucket_id, &[(hash, data.len() as u64)]).await;

    let status = commit_resp.status();
    let body: Value = commit_resp.json().await.unwrap();
    assert_eq!(status, StatusCode::OK, "commit failed: {body:?}");
    (hash_hex, commitment, body)
}

/// `//Alice`'s sr25519 public key, used to verify signatures from the server.
fn alice_public() -> sr25519::Public {
    common::test_member_pair().public()
}

/// The one entry of a response's `provider_signatures`, from the test
/// provider: 0x-prefixed hex of a SCALE-encoded `MultiSignature`.
fn provider_signature(body: &Value) -> sp_runtime::MultiSignature {
    use codec::Decode;
    let signatures = body["provider_signatures"].as_array().unwrap();
    assert_eq!(signatures.len(), 1);
    assert_eq!(signatures[0]["signer"], alice_public().to_ss58check());
    let sig_hex = signatures[0]["signature"].as_str().unwrap();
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

    let (_chunk_hash, commitment, body) = upload_and_commit(&server, bucket_id).await;

    // Defensive: if the zero-byte placeholder ever returns, this catches it.
    let sig = expect_sr25519(provider_signature(&body));
    assert_ne!(
        sig.0, [0u8; 64],
        "server returned zero-byte placeholder instead of a real signature"
    );

    // The payload a writer builds from the commitment it computed.
    let payload =
        CommitmentPayload::new(server::GENESIS_HASH, bucket_id, AgreementId(0), commitment);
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
        .get(server.url(&format!(
            "/checkpoint-signature?bucket_id={bucket_id}&agreement_id=0"
        )))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();

    let mmr_root = body["mmr_root"].as_str().unwrap().parse::<H256>().unwrap();
    let start_seq = body["start_seq"].as_u64().unwrap();
    let leaf_count = body["leaf_count"].as_u64().unwrap();
    assert!(leaf_count > 0, "leaf_count must be the real on-disk value");

    let sig = expect_sr25519(provider_signature(&body));
    assert_ne!(sig.0, [0u8; 64]);

    let payload = CommitmentPayload::new(
        server::GENESIS_HASH,
        bucket_id,
        AgreementId(0),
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

/// Upload `data` as one chunk of `bucket_id` and commit it. Returns the
/// commitment the writer computed.
async fn upload_and_commit_chunk(server: &TestServer, bucket_id: u64, data: &[u8]) -> Commitment {
    let resp = server
        .client
        .request_bucket(Method::PUT, server.url("/node"), bucket_id)
        .json(&json!({ "bucket_id": bucket_id, "data": BASE64.encode(data), "children": null }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let leaf = (storage_primitives::hash_leaf(data), data.len() as u64);
    let (commitment, resp) = commit(server, bucket_id, &[leaf]).await;
    assert_eq!(resp.status(), StatusCode::OK);
    commitment
}

/// Upload `data` as one chunk and commit it on the empty MMR at `start_seq`
/// 0. Returns the commitment the writer computed and the response.
async fn commit_on_empty(
    server: &TestServer,
    bucket_id: u64,
    data: &[u8],
) -> (Commitment, reqwest::Response) {
    let resp = server
        .client
        .request_bucket(Method::PUT, server.url("/node"), bucket_id)
        .json(&json!({ "bucket_id": bucket_id, "data": BASE64.encode(data), "children": null }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let root = storage_primitives::hash_leaf(data);
    let mut peaks = Vec::new();
    let leaf = MmrLeaf {
        leaf_version: LEAF_VERSION,
        data_root: root,
        data_size: data.len() as u64,
    };
    append(&mut peaks, 0, &leaf).unwrap();
    let commitment = Commitment {
        mmr_root: bag_peaks(&peaks),
        start_seq: 0,
        leaf_count: 1,
    };
    let response = server
        .client
        .request_bucket(Method::POST, server.url("/commit"), bucket_id)
        .json(&commit_body(
            bucket_id,
            &Commitment::empty(0),
            &[&format!("{root:#x}")],
        ))
        .send()
        .await
        .unwrap();
    (commitment, response)
}

/// Two writers commit on the same base: the second commit is a fork, and the
/// node serves the peaks of both commitments.
#[tokio::test]
async fn commit_on_an_earlier_commitment_is_a_fork_with_its_own_peaks() {
    let server = TestServer::new().await;
    let (first, resp) = commit_on_empty(&server, 1, b"first writer").await;
    assert_eq!(resp.status(), StatusCode::OK);
    let (second, resp) = commit_on_empty(&server, 1, b"second writer").await;
    assert_eq!(resp.status(), StatusCode::OK);

    let peaks_of = |query: String| {
        server
            .client
            .get(server.url(&format!("/mmr_peaks?bucket_id=1{query}")))
            .send()
    };
    let by_commitment = |c: Commitment| {
        format!(
            "&mmr_root={:#x}&start_seq={}&leaf_count={}",
            c.mmr_root, c.start_seq, c.leaf_count
        )
    };
    for commitment in [first, second] {
        let body: Value = peaks_of(by_commitment(commitment))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let peaks: Vec<H256> = serde_json::from_value(body["peaks"].clone()).unwrap();
        assert_eq!(bag_peaks(&peaks), commitment.mmr_root);
    }

    let unknown = Commitment {
        mmr_root: H256::repeat_byte(9),
        ..first
    };
    let resp = peaks_of(by_commitment(unknown)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "unknown_commitment");

    let resp = peaks_of("&start_seq=0".to_string()).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

/// A commit whose result does not extend the bucket's on-chain snapshot
/// fails with 409 `base_superseded`.
#[tokio::test]
async fn commit_that_does_not_extend_the_snapshot_is_superseded() {
    let snapshot = {
        let server = TestServer::new().await;
        commit_on_empty(&server, 1, b"checkpointed").await.0
    };
    let server = TestServer::start(move |mut deps| {
        deps.auth = std::sync::Arc::new(provider_auth::Authenticator::new(
            provider_auth::StaticMembershipResolver::new(provider_auth::BucketAccess {
                snapshot: Some(snapshot),
                ..provider_auth::StaticMembershipResolver::private(vec![(
                    common::test_member_account(),
                    storage_primitives::Role::Admin,
                )
                    .into()])
                .access
            }),
        ));
        ProviderState::with_seed(deps, server::PROVIDER_SEED).unwrap()
    })
    .await;

    let (_, resp) = commit_on_empty(&server, 1, b"another history").await;

    assert_eq!(resp.status(), StatusCode::CONFLICT);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "base_superseded");
}

/// With the snapshot in `prev_*`, `/checkpoint-signature` returns the proof
/// that the snapshot's MMR is a prefix of the provider's, only when the
/// provider's commitment appends to it, and rejects a snapshot ahead of it.
#[tokio::test]
async fn checkpoint_signature_returns_the_consistency_proof_from_the_snapshot() {
    let server = TestServer::new().await;
    let bucket_id = 8;
    let snapshot = upload_and_commit_chunk(&server, bucket_id, b"first").await;
    upload_and_commit_chunk(&server, bucket_id, b"second").await;
    let current = upload_and_commit_chunk(&server, bucket_id, b"third").await;

    let get = |query: String| {
        server
            .client
            .get(server.url(&format!(
                "/checkpoint-signature?bucket_id={bucket_id}&agreement_id=0{query}"
            )))
            .send()
    };
    let proof_for = |start_seq: u64, leaf_count: u64| {
        get(format!(
            "&prev_start_seq={start_seq}&prev_leaf_count={leaf_count}"
        ))
    };

    let resp = proof_for(0, 1).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["leaf_count"], 3);
    let proof: storage_primitives::MmrConsistencyProof =
        serde_json::from_value(body["consistency_proof"].clone()).unwrap();
    assert!(storage_primitives::verify_consistency_proof(
        &proof, &snapshot, &current
    ));

    // No proof without a snapshot, for a snapshot without leaves, or for the
    // provider's own commitment.
    for resp in [
        get(String::new()).await,
        proof_for(0, 0).await,
        proof_for(0, 3).await,
    ] {
        let resp = resp.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.unwrap();
        assert!(body.get("consistency_proof").is_none(), "{body}");
    }

    // A snapshot ahead of the provider: more leaves, or a later start.
    for resp in [proof_for(0, 4).await, proof_for(1, 0).await] {
        let resp = resp.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error"], "prev_out_of_range");
    }

    // Half a snapshot.
    let resp = get("&prev_start_seq=0".to_string()).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn commitment_signature_does_not_verify_under_a_different_key() {
    // Negative control: //Bob must not be able to take credit for //Alice's
    // signature. Catches accidental no-op verifiers.
    let server = TestServer::new().await;
    let bucket_id = 9;

    let (_h, commitment, body) = upload_and_commit(&server, bucket_id).await;
    let sig = expect_sr25519(provider_signature(&body));
    let encoded =
        CommitmentPayload::new(server::GENESIS_HASH, bucket_id, AgreementId(0), commitment)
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

    let (_h, commitment, body) = upload_and_commit(&server, bucket_id).await;

    let sig = match provider_signature(&body) {
        sp_runtime::MultiSignature::Ed25519(sig) => sig,
        other => panic!("expected an Ed25519 signature, got {other:?}"),
    };

    let payload =
        CommitmentPayload::new(server::GENESIS_HASH, bucket_id, AgreementId(0), commitment);
    let alice_ed = ed25519::Pair::from_string(server::PROVIDER_SEED, None)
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
            "data": BASE64.encode(data),
            "children": null,
        }))
        .send()
        .await
        .unwrap();

    let resp = server
        .client
        .post(server.url("/commit"))
        .json(&commit_body(1, &Commitment::default(), &[&hash_hex]))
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
            "data": BASE64.encode(data),
            "children": null,
        }))
        .send()
        .await
        .unwrap();
    server
        .client
        .post(server.url("/commit"))
        .json(&commit_body(1, &Commitment::default(), &[&hash_hex]))
        .send()
        .await
        .unwrap();

    let resp = server
        .client
        .get(server.url("/commitment?bucket_id=1&agreement_id=0"))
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
            "data": BASE64.encode(data),
            "children": null,
        }))
        .send()
        .await
        .unwrap();
    server
        .client
        .post(server.url("/commit"))
        .json(&commit_body(1, &Commitment::default(), &[&hash_hex]))
        .send()
        .await
        .unwrap();

    let resp = server
        .client
        .get(server.url("/commitment?bucket_id=1&agreement_id=0"))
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
            "data": BASE64.encode(data),
            "children": null,
        }))
        .send()
        .await
        .unwrap();
    server
        .client
        .post(server.url("/commit"))
        .json(&commit_body(1, &Commitment::default(), &[&hash_hex]))
        .send()
        .await
        .unwrap();

    let resp = server
        .client
        .post(server.url("/delete"))
        .json(&json!({
            "bucket_id": 1,
            "agreement_id": 0,
            "new_start_seq": 1,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "signing_unavailable");
}

// ─────────────────────────────────────────────────────────────────────────────
// Chunk proof endpoint
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_chunk_proof_endpoint() {
    let server = TestServer::new().await;
    let (hash_hex, ..) = upload_and_commit(&server, 1).await;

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
    let (hash_hex, ..) = upload_and_commit(&server, 1).await;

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
// partial, the only shape `PUT /node` accepts.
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
    let data_size = chunks.iter().map(|chunk| chunk.len() as u64).sum();
    let (_, response) = commit(&server, 1, &[(root, data_size)]).await;
    assert_eq!(response.status(), StatusCode::OK);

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

/// The commitment in a `/commitment` response.
fn commitment_of(body: &Value) -> Commitment {
    serde_json::from_value(body.clone()).unwrap()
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
    let (_, commitment, _) = upload_and_commit(&server, 1).await;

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
    let (_, older, _) = upload_and_commit(&server, 1).await;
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
    let (_, commitment, _) = upload_and_commit(&server, 1).await;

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
    let (hash_hex, ..) = upload_and_commit(&server, 1).await;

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
// Delete happy path
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_delete_happy_path() {
    let server = TestServer::new().await;

    // Commit two data roots
    let data1 = b"chunk-for-delete-1";
    let hash1 = storage_primitives::hash_leaf(data1);

    let data2 = b"chunk-for-delete-2";
    let hash2 = storage_primitives::hash_leaf(data2);

    for data in [&data1[..], &data2[..]] {
        server
            .client
            .put(server.url("/node"))
            .json(&json!({
                "bucket_id": 1,
                "data": BASE64.encode(data),
                "children": null,
            }))
            .send()
            .await
            .unwrap();
    }

    let (_, response) = commit(
        &server,
        1,
        &[(hash1, data1.len() as u64), (hash2, data2.len() as u64)],
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    // Delete with new_start_seq=1 (removes first leaf)
    let resp = server
        .client
        .post(server.url("/delete"))
        .json(&json!({
            "bucket_id": 1,
            "agreement_id": 0,
            "new_start_seq": 1,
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
    let sig = expect_sr25519(provider_signature(&body));
    assert_ne!(sig.0, [0u8; 64], "delete returned a zeroed placeholder");

    let payload = CommitmentPayload::new(
        server::GENESIS_HASH,
        1,
        AgreementId(0),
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

    let resp = server
        .client
        .put(server.url("/node"))
        .json(&json!({
            "bucket_id": 1,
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
        .json(&commit_body(1, &Commitment::default(), &["not_hex"]))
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
            "data": BASE64.encode(data),
            "children": null,
        }))
        .send()
        .await
        .unwrap();

    let resp = server
        .client
        .post(server.url("/commit"))
        .json(&commit_body(1, &Commitment::default(), &[&hash_hex]))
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

/// Bytes in a full chunk.
const CHUNK: u64 = DEFAULT_CHUNK_SIZE as u64;

/// Upload a data root of two full chunks and a shorter last one to bucket 1.
/// Returns the root and the chunk hashes.
async fn upload_three_chunks(server: &TestServer) -> (H256, Vec<H256>) {
    let full = [1u8, 2].map(|byte| vec![byte; CHUNK as usize]);
    upload_chunk_tree(server, &[&full[0], &full[1], &b"end"[..]]).await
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
    // The provider returns each node's hash.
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
                "data": data,
                "children": children,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["hash"], format!("{hash:#x}"));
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
        (
            &*format!("offset={CHUNK}&length={CHUNK}"),
            1,
            vec![leaves[1]],
        ),
        (
            &*format!("offset={}&length={}", CHUNK + 1, 2 * CHUNK),
            1,
            vec![leaves[1], leaves[2]],
        ),
        ("offset=0&length=0", 0, vec![]),
        (
            &*format!("offset={}&length={}", u64::MAX, u64::MAX),
            u64::MAX / CHUNK,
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
    for (limits, expected) in [((u64::MAX, 2), 2), ((CHUNK + 4, u64::MAX), 1)] {
        let server = TestServer::start(|deps| {
            ProviderState::with_seed(deps, server::PROVIDER_SEED)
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
                "/read?bucket_id=1&data_root={root:#x}&offset=0&length={}",
                3 * CHUNK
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

// ─────────────────────────────────────────────────────────────────────────────
// Metrics
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn metrics_record_requests_and_client_traffic() {
    use substrate_prometheus_endpoint::prometheus::{Registry, TextEncoder};

    // Prefixed as the node's registry is.
    let registry = Registry::new_custom(Some("provider".into()), None).unwrap();
    let server = TestServer::start(|deps| {
        ProviderState::with_seed(deps, server::PROVIDER_SEED)
            .expect("//Alice is a valid SURI")
            .with_metrics(Some(
                provider_http::HttpMetrics::register(&registry).expect("fresh registry"),
            ))
    })
    .await;

    // Upload one chunk, commit it, then read it back through `/node` and `/read`.
    let (hash_hex, ..) = upload_and_commit(&server, 1).await;
    let chunk_len = b"chunk-for-signature-tests".len();
    let absent = format!("{:#x}", H256::repeat_byte(0x99));
    for (path, status) in [
        (format!("/node?bucket_id=1&hash={hash_hex}"), StatusCode::OK),
        (
            format!("/read?bucket_id=1&data_root={hash_hex}&offset=0&length=100"),
            StatusCode::OK,
        ),
        // A failed request, and a path no route matches.
        (
            format!("/node?bucket_id=1&hash={absent}"),
            StatusCode::NOT_FOUND,
        ),
        ("/not-a-route".to_string(), StatusCode::NOT_FOUND),
    ] {
        let resp = server.client.get(server.url(&path)).send().await.unwrap();
        assert_eq!(resp.status(), status, "{path}");
    }
    // A method name outside the fixed label set.
    let resp = server
        .client
        .request_bucket(Method::from_bytes(b"FOO").unwrap(), server.url("/node"), 1)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);

    // What a scrape returns: labelled by route template, method and status,
    // never by the raw URI. `GET /node` and `GET /read` each serve the chunk.
    let scrape = TextEncoder::new()
        .encode_to_string(&registry.gather())
        .unwrap();
    for line in [
        r#"provider_http_requests_total{method="PUT",route="/node",status="200"} 1"#,
        r#"provider_http_requests_total{method="POST",route="/commit",status="200"} 1"#,
        r#"provider_http_requests_total{method="GET",route="/node",status="200"} 1"#,
        r#"provider_http_requests_total{method="GET",route="/read",status="200"} 1"#,
        r#"provider_http_requests_total{method="GET",route="/node",status="404"} 1"#,
        r#"provider_http_requests_total{method="GET",route="unmatched",status="404"} 1"#,
        r#"provider_http_requests_total{method="other",route="/node",status="405"} 1"#,
        r#"provider_http_request_duration_seconds_count{method="GET",route="/node"} 2"#,
        r#"provider_http_request_duration_seconds_count{method="PUT",route="/node"} 1"#,
        &format!("provider_http_upload_bytes_total {chunk_len}"),
        &format!("provider_http_download_bytes_total {}", 2 * chunk_len),
    ] {
        assert!(
            scrape.lines().any(|l| l == line),
            "missing {line}\n{scrape}"
        );
    }
}
