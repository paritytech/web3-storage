// SPDX-License-Identifier: Apache-2.0

//! Integration tests for `StorageUserClient`.
//!
//! Each test spins up a real in-process provider node on a random port so
//! there is no external dependency. On-chain operations are not exercised
//! here — see the end-to-end demo in `justfile` for those.

use client_test_support::{
    make_client, start_test_provider, start_test_provider_without_agreement,
};
use sp_core::H256;
use std::num::NonZeroU64;
use storage_client::{
    ChunkingStrategy, ClientError, ClientVerifier, EncryptionKey, Node, ENCRYPTION_OVERHEAD,
};
use storage_primitives::DEFAULT_CHUNK_SIZE;

/// Chunks in one full `/read` response of the test provider.
const PAGE_CHUNKS: usize =
    (provider_http::ReadLimits::DEFAULT_MAX_BYTES / DEFAULT_CHUNK_SIZE as u64) as usize;

// ============================================================================
// Health
// ============================================================================

#[tokio::test]
async fn test_health_check() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let health = client.health().await.unwrap();
    assert_eq!(health.status, "healthy");
}

// ============================================================================
// Upload
// ============================================================================

#[tokio::test]
async fn test_upload_returns_nonzero_root() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let data_root = client
        .upload(1, b"Hello, World!", ChunkingStrategy::default())
        .await
        .unwrap();

    assert_ne!(data_root, H256::zero());
}

#[tokio::test]
async fn test_upload_empty_data_returns_error() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let result = client.upload(1, b"", ChunkingStrategy::default()).await;

    // Empty data has no Merkle leaves — the client should surface a clear error.
    assert!(result.is_err(), "expected error for empty upload, got Ok");
}

#[tokio::test]
async fn test_upload_large_data_multiple_chunks() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let chunk_size = 1024usize;
    let data: Vec<u8> = (0..chunk_size * 3 + 500).map(|i| (i % 256) as u8).collect();

    let data_root = client
        .upload(1, &data, ChunkingStrategy::Fixed(chunk_size))
        .await
        .unwrap();

    assert_ne!(data_root, H256::zero());
}

#[tokio::test]
async fn test_upload_rejects_chunk_size_outside_the_allowed_range() {
    // Nothing listens here, so a request would fail with `ClientError::Http`.
    let client = make_client("http://127.0.0.1:1".to_string());

    for chunk_size in [0, DEFAULT_CHUNK_SIZE as usize + 1] {
        let err = client
            .upload(1, b"data", ChunkingStrategy::Fixed(chunk_size))
            .await
            .unwrap_err();
        assert!(
            matches!(err, ClientError::Config(_)),
            "chunk size {chunk_size}: {err:?}"
        );
    }
}

#[tokio::test]
async fn test_upload_rejects_empty_data() {
    // Nothing listens here, so a request would fail with `ClientError::Http`.
    let client = make_client("http://127.0.0.1:1".to_string());

    let err = client
        .upload(1, b"", ChunkingStrategy::default())
        .await
        .unwrap_err();
    assert!(matches!(err, ClientError::Config(_)), "{err:?}");
}

#[tokio::test]
async fn test_same_data_produces_same_root() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let data = b"deterministic content";

    let root1 = client
        .upload(1, data, ChunkingStrategy::default())
        .await
        .unwrap();
    let root2 = client
        .upload(2, data, ChunkingStrategy::default())
        .await
        .unwrap();

    // Content-addressed storage: same bytes → same root regardless of bucket.
    assert_eq!(root1, root2);
}

#[tokio::test]
async fn test_different_data_produces_different_roots() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let root1 = client
        .upload(1, b"data version one", ChunkingStrategy::default())
        .await
        .unwrap();
    let root2 = client
        .upload(1, b"data version two", ChunkingStrategy::default())
        .await
        .unwrap();

    assert_ne!(root1, root2);
}

// ============================================================================
// Commit
// ============================================================================

#[tokio::test]
async fn test_upload_then_commit() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let data_root = client
        .upload(1, b"Test data for commit", ChunkingStrategy::default())
        .await
        .unwrap();

    let commit = client.commit(1, vec![data_root]).await.unwrap();

    assert_ne!(commit.mmr_root, sp_core::H256::zero());
    assert_eq!(commit.start_seq, 0);
    assert_eq!(commit.leaf_indices, vec![0]);
}

#[tokio::test]
async fn test_commit_rejects_upload_with_non_default_chunk_size() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let chunk_size = 1024usize;
    let data: Vec<u8> = (0..chunk_size * 2).map(|i| (i % 251) as u8).collect();

    let data_root = client
        .upload(1, &data, ChunkingStrategy::Fixed(chunk_size))
        .await
        .unwrap();

    let err = client
        .commit(1, vec![data_root])
        .await
        .err()
        .expect("commit must be rejected");
    assert!(
        matches!(err, ClientError::HttpStatus { status: 400, .. }),
        "got {err}"
    );
}

#[tokio::test]
async fn test_sequential_commits_increment_leaf_index() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let root1 = client
        .upload(1, b"First piece of data", ChunkingStrategy::default())
        .await
        .unwrap();
    let commit1 = client.commit(1, vec![root1]).await.unwrap();
    assert_eq!(commit1.leaf_indices, vec![0]);

    let root2 = client
        .upload(1, b"Second piece of data", ChunkingStrategy::default())
        .await
        .unwrap();
    let commit2 = client.commit(1, vec![root2]).await.unwrap();
    assert_eq!(commit2.leaf_indices, vec![1]);
}

#[tokio::test]
async fn test_batch_commit_multiple_roots() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let root1 = client
        .upload(1, b"Part 1", ChunkingStrategy::default())
        .await
        .unwrap();
    let root2 = client
        .upload(1, b"Part 2", ChunkingStrategy::default())
        .await
        .unwrap();
    let root3 = client
        .upload(1, b"Part 3", ChunkingStrategy::default())
        .await
        .unwrap();

    let commit = client.commit(1, vec![root1, root2, root3]).await.unwrap();

    assert_eq!(commit.leaf_indices, vec![0, 1, 2]);
}

#[tokio::test]
async fn test_commit_nonexistent_root_returns_error() {
    let url = start_test_provider().await;
    let client = make_client(url);

    // First upload so the bucket is initialised, then commit a random root.
    client
        .upload(1, b"seed", ChunkingStrategy::default())
        .await
        .unwrap();

    let phantom = H256::from_slice(&[0xAB; 32]);
    let result = client.commit(1, vec![phantom]).await;

    assert!(
        result.is_err(),
        "committing a root that was never uploaded should fail"
    );
}

// ============================================================================
// Download / roundtrip
// ============================================================================

#[tokio::test]
async fn test_upload_commit_download_roundtrip() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let original = b"This is the original data that we want to store and retrieve.";
    let data_root = client
        .upload(1, original, ChunkingStrategy::default())
        .await
        .unwrap();
    client.commit(1, vec![data_root]).await.unwrap();

    let retrieved = client
        .download(
            1,
            &data_root,
            original.len() as u64,
            0,
            original.len() as u64,
        )
        .await
        .unwrap();

    assert_eq!(retrieved, original);
}

#[tokio::test]
async fn test_download_full_roundtrip() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let original = b"download_full should return the complete blob";
    let data_root = client
        .upload(1, original, ChunkingStrategy::default())
        .await
        .unwrap();
    client.commit(1, vec![data_root]).await.unwrap();

    let retrieved = client.download_full(1, &data_root).await.unwrap();

    assert_eq!(retrieved, original);
}

/// Data larger than one `/read` page: the client reads it in several pages.
#[tokio::test]
async fn test_download_more_than_one_read_page() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let chunk_size = DEFAULT_CHUNK_SIZE as usize;
    let len = chunk_size * PAGE_CHUNKS + 100;
    let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
    let data_root = client
        .upload(1, &data, ChunkingStrategy::default())
        .await
        .unwrap();
    client.commit(1, vec![data_root]).await.unwrap();

    let full = client.download_full(1, &data_root).await.unwrap();
    assert_eq!(full, data);

    let range = client
        .download(1, &data_root, len as u64, 10, len as u64 - 20)
        .await
        .unwrap();
    assert_eq!(range, &data[10..len - 10]);
}

/// A root of 32-byte chunks that takes more than one `/read` response: the
/// client continues with the provider's chunk size, not 256 KiB.
#[tokio::test]
async fn test_download_full_of_small_chunks_over_several_pages() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let chunks = provider_http::ReadLimits::DEFAULT_MAX_CHUNKS as usize + 10;
    let data: Vec<u8> = (0..chunks * 32).map(|i| (i % 251) as u8).collect();
    let data_root = client
        .upload(1, &data, ChunkingStrategy::Fixed(32))
        .await
        .unwrap();

    let full = client.download_full(1, &data_root).await.unwrap();
    assert_eq!(full, data);
}

/// Data of exactly one `/read` page: the chunk count ends the download.
#[tokio::test]
async fn test_download_exact_read_page() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let page_len = DEFAULT_CHUNK_SIZE as usize * PAGE_CHUNKS;
    let data: Vec<u8> = (0..page_len).map(|i| (i % 251) as u8).collect();
    let data_root = client
        .upload(1, &data, ChunkingStrategy::default())
        .await
        .unwrap();
    client.commit(1, vec![data_root]).await.unwrap();

    let full = client.download_full(1, &data_root).await.unwrap();
    assert_eq!(full, data);
}

/// A range that starts in the second `/read` page.
#[tokio::test]
async fn test_download_range_in_second_read_page() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let chunk_size = DEFAULT_CHUNK_SIZE as usize;
    let page_len = chunk_size * PAGE_CHUNKS;
    let len = page_len + chunk_size * 2;
    let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
    let data_root = client
        .upload(1, &data, ChunkingStrategy::default())
        .await
        .unwrap();
    client.commit(1, vec![data_root]).await.unwrap();

    let offset = page_len + 7;
    let range = client
        .download(1, &data_root, len as u64, offset as u64, chunk_size as u64)
        .await
        .unwrap();
    assert_eq!(range, &data[offset..offset + chunk_size]);
}

/// An offset past the end of the data returns no bytes. The offset of one
/// `DEFAULT_CHUNK_SIZE` is past the first chunk boundary, where the provider,
/// which maps offsets with the 4-byte first chunk, and the client disagree on
/// the chunk index.
#[tokio::test]
async fn test_download_offset_past_end() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let data_root = client
        .upload(1, b"tiny", ChunkingStrategy::default())
        .await
        .unwrap();
    client.commit(1, vec![data_root]).await.unwrap();

    for offset in [4, 10, u64::from(DEFAULT_CHUNK_SIZE)] {
        let retrieved = client.download(1, &data_root, 4, offset, 5).await.unwrap();
        assert!(retrieved.is_empty(), "offset {offset}");
    }
}

/// A range of no bytes returns no bytes, not `VerificationFailed`, which
/// reports a provider that sent wrong data.
#[tokio::test]
async fn test_download_empty_range() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let data_root = client
        .upload(1, b"tiny", ChunkingStrategy::default())
        .await
        .unwrap();
    client.commit(1, vec![data_root]).await.unwrap();

    let zero_length = client.download(1, &data_root, 4, 0, 0).await.unwrap();
    assert!(zero_length.is_empty());
    let zero_size = client.download(1, &data_root, 0, 0, 4).await.unwrap();
    assert!(zero_size.is_empty());
}

/// A length past the end of the data returns the data up to its end.
#[tokio::test]
async fn test_download_length_past_end() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let original = b"short blob";
    let data_root = client
        .upload(1, original, ChunkingStrategy::default())
        .await
        .unwrap();
    client.commit(1, vec![data_root]).await.unwrap();

    let retrieved = client
        .download(1, &data_root, original.len() as u64, 0, 1024u64.pow(4))
        .await
        .unwrap();
    assert_eq!(retrieved, original);
}

#[tokio::test]
async fn test_download_partial_offset() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let chunk_size = storage_primitives::DEFAULT_CHUNK_SIZE as usize;
    let data: Vec<u8> = (0..chunk_size * 2).map(|i| (i % 251) as u8).collect();
    let data_root = client
        .upload(1, &data, ChunkingStrategy::default())
        .await
        .unwrap();
    client.commit(1, vec![data_root]).await.unwrap();

    // Download chunk 0
    let chunk0 = client
        .download(1, &data_root, data.len() as u64, 0, chunk_size as u64)
        .await
        .unwrap();
    assert_eq!(chunk0, &data[..chunk_size]);
}

// ============================================================================
// Read node
// ============================================================================

#[tokio::test]
async fn test_read_node_returns_leaf_data() {
    let url = start_test_provider().await;
    let client = make_client(url);

    // Single-chunk upload: the data root IS the leaf hash.
    let data = b"small leaf data";
    let data_root = client
        .upload(1, data, ChunkingStrategy::default())
        .await
        .unwrap();

    let node = client.read_node(1, &data_root).await.unwrap();

    assert_eq!(node, Node::Chunk(data.to_vec()));
}

#[tokio::test]
async fn test_read_node_verified_passes_for_valid_hash() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let data = b"node to verify";
    let data_root = client
        .upload(1, data, ChunkingStrategy::default())
        .await
        .unwrap();

    let verified = client.read_node_verified(1, &data_root).await.unwrap();

    assert_eq!(verified, Node::Chunk(data.to_vec()));
}

#[tokio::test]
async fn test_read_node_verified_checks_an_internal_node_by_its_children() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let chunk_size = 1024usize;
    let data: Vec<u8> = (0..chunk_size * 2).map(|i| (i % 251) as u8).collect();
    let data_root = client
        .upload(1, &data, ChunkingStrategy::Fixed(chunk_size))
        .await
        .unwrap();

    // The root of a two-chunk file is an internal node; the provider serves
    // its two child hashes.
    let node = client.read_node(1, &data_root).await.unwrap();
    assert!(
        matches!(node, Node::Internal { .. }),
        "a two-chunk root is an internal node"
    );
    assert_eq!(
        client.read_node_verified(1, &data_root).await.unwrap(),
        node
    );
}

#[tokio::test]
async fn test_read_node_fails_for_unknown_hash() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let phantom = H256::from_slice(&[0xFF; 32]);
    let result = client.read_node(1, &phantom).await;

    assert!(result.is_err(), "reading a non-existent node should fail");
}

#[tokio::test]
async fn test_read_internal_node_has_children() {
    let url = start_test_provider().await;
    let client = make_client(url);

    // Two chunks → root is an internal node with two leaf children.
    let chunk_size = 8usize;
    let data = b"leftright"; // 9 bytes → 2 chunks with size 8
    let data_root = client
        .upload(1, data, ChunkingStrategy::Fixed(chunk_size))
        .await
        .unwrap();

    let node = client.read_node(1, &data_root).await.unwrap();

    assert!(
        matches!(node, Node::Internal { .. }),
        "two-chunk upload should produce a root with two children"
    );
    assert_eq!(
        client.read_node_verified(1, &data_root).await.unwrap(),
        node
    );
}

// ============================================================================
// Encryption
// ============================================================================

#[tokio::test]
async fn test_encryption_roundtrip() {
    let url = start_test_provider().await;
    let key = EncryptionKey::generate();
    let client = make_client(url).with_encryption_key(&key);

    assert!(client.is_encryption_enabled());

    let original = b"secret message that the provider never sees in plaintext";
    let data_root = client
        .upload(1, original, ChunkingStrategy::default())
        .await
        .unwrap();
    client.commit(1, vec![data_root]).await.unwrap();

    // The provider stores ciphertext, which is larger than the plaintext by
    // ENCRYPTION_OVERHEAD bytes.  We must fetch the full ciphertext so the
    // cipher can verify the authentication tag before decrypting.
    let enc_len = (original.len() + ENCRYPTION_OVERHEAD) as u64;
    let retrieved = client
        .download(1, &data_root, enc_len, 0, enc_len)
        .await
        .unwrap();

    assert_eq!(retrieved, original);
}

#[tokio::test]
async fn test_encrypted_upload_differs_from_plaintext_upload() {
    let url = start_test_provider().await;

    let data = b"same content, different roots";

    // Plain upload
    let plain_client = make_client(url.clone());
    let plain_root = plain_client
        .upload(1, data, ChunkingStrategy::default())
        .await
        .unwrap();

    // Encrypted upload
    let key = EncryptionKey::generate();
    let enc_client = make_client(url).with_encryption_key(&key);
    let enc_root = enc_client
        .upload(2, data, ChunkingStrategy::default())
        .await
        .unwrap();

    // Encrypted ciphertext differs from plaintext → different content-addressed root.
    assert_ne!(
        plain_root, enc_root,
        "encrypted upload should produce a different data root than plaintext"
    );
}

#[tokio::test]
async fn test_decryption_with_wrong_key_fails() {
    let url = start_test_provider().await;

    let key1 = EncryptionKey::generate();
    let client1 = make_client(url.clone()).with_encryption_key(&key1);

    let data = b"secret";
    let data_root = client1
        .upload(1, data, ChunkingStrategy::default())
        .await
        .unwrap();
    client1.commit(1, vec![data_root]).await.unwrap();

    // Try to decrypt with a different key.
    // We must request the full ciphertext length so the cipher can attempt
    // tag verification (and fail) rather than returning empty data.
    let key2 = EncryptionKey::generate();
    let client2 = make_client(url).with_encryption_key(&key2);
    let enc_len = (data.len() + ENCRYPTION_OVERHEAD) as u64;

    let result = client2.download(1, &data_root, enc_len, 0, enc_len).await;

    assert!(
        result.is_err(),
        "decrypting with wrong key should return an error"
    );
}

// ============================================================================
// Commitment query
// ============================================================================

#[tokio::test]
async fn test_get_commitment_reflects_uploads() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let root = client
        .upload(1, b"Data for commitment test", ChunkingStrategy::default())
        .await
        .unwrap();
    client.commit(1, vec![root]).await.unwrap();

    let commitment = client.get_commitment(1).await.unwrap();

    assert_eq!(commitment.bucket_id, 1);
    assert_eq!(commitment.leaf_count, 1);
    assert_eq!(commitment.start_seq, 0);
    assert_ne!(commitment.mmr_root, sp_core::H256::zero());
}

#[tokio::test]
async fn test_sequential_commits_grow_leaf_count() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let root1 = client
        .upload(1, b"Leaf 1", ChunkingStrategy::default())
        .await
        .unwrap();
    client.commit(1, vec![root1]).await.unwrap();

    let root2 = client
        .upload(1, b"Leaf 2", ChunkingStrategy::default())
        .await
        .unwrap();
    client.commit(1, vec![root2]).await.unwrap();

    let commitment = client.get_commitment(1).await.unwrap();
    assert_eq!(commitment.leaf_count, 2);
}

#[tokio::test]
async fn test_get_commitment_fails_for_empty_bucket() {
    let url = start_test_provider().await;
    let client = make_client(url);

    // Bucket 99 has never received any data.
    let result = client.get_commitment(99).await;

    assert!(
        result.is_err(),
        "get_commitment on a bucket with no data should fail"
    );
}

// ============================================================================
// Check exists
// ============================================================================

#[tokio::test]
async fn test_check_exists_distinguishes_present_and_absent() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let data_root = client
        .upload(1, b"Data to check existence", ChunkingStrategy::default())
        .await
        .unwrap();

    let absent = H256::from_slice(&[0xDE; 32]);
    let response = client
        .check_exists(1, vec![data_root, absent])
        .await
        .unwrap();

    assert!(!response.exists.is_empty(), "uploaded root should exist");
    assert!(!response.missing.is_empty(), "dummy hash should be missing");
}

#[tokio::test]
async fn test_check_exists_all_present() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let root1 = client
        .upload(1, b"exists a", ChunkingStrategy::default())
        .await
        .unwrap();
    let root2 = client
        .upload(1, b"exists b", ChunkingStrategy::default())
        .await
        .unwrap();

    let response = client.check_exists(1, vec![root1, root2]).await.unwrap();

    assert_eq!(response.missing.len(), 0, "all uploaded roots should exist");
    assert_eq!(response.exists.len(), 2);
}

#[tokio::test]
async fn test_check_exists_all_absent() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let phantom1 = H256::from_slice(&[0x11; 32]);
    let phantom2 = H256::from_slice(&[0x22; 32]);

    let response = client
        .check_exists(1, vec![phantom1, phantom2])
        .await
        .unwrap();

    assert_eq!(response.exists.len(), 0, "no roots should be found");
    assert_eq!(response.missing.len(), 2);
}

// ============================================================================
// Spot check
// ============================================================================

#[tokio::test]
async fn test_spot_check_passes_for_valid_data() {
    let url = start_test_provider().await;
    let mut client = make_client(url);

    let data = b"spot check me";
    let data_root = client
        .upload(1, data, ChunkingStrategy::default())
        .await
        .unwrap();
    client.commit(1, vec![data_root]).await.unwrap();

    let passed = client.spot_check(1, &data_root, 0, 1).await.unwrap();

    assert!(passed, "spot check on valid data should pass");
}

/// The provider stores ciphertext, so a spot check verifies a chunk of
/// ciphertext against `data_root` and does not decrypt it: one chunk of the
/// ciphertext does not decrypt on its own.
#[tokio::test]
async fn test_spot_check_passes_for_encrypted_data() {
    let url = start_test_provider().await;
    let key = EncryptionKey::generate();
    let mut client = make_client(url).with_encryption_key(&key);

    let data = vec![7u8; DEFAULT_CHUNK_SIZE as usize];
    let data_root = client
        .upload(1, &data, ChunkingStrategy::default())
        .await
        .unwrap();
    client.commit(1, vec![data_root]).await.unwrap();

    let chunk_count = (data.len() + ENCRYPTION_OVERHEAD).div_ceil(DEFAULT_CHUNK_SIZE as usize);
    assert_eq!(chunk_count, 2);
    for chunk_index in 0..chunk_count as u64 {
        let passed = client
            .spot_check(1, &data_root, chunk_index, chunk_count as u64)
            .await
            .unwrap();
        assert!(passed, "chunk {chunk_index}");
    }
    let total_chunks = NonZeroU64::new(chunk_count as u64).unwrap();
    let by_verifier = ClientVerifier::new()
        .spot_check_batch(&client, 1, &data_root, 4, total_chunks)
        .await
        .unwrap();
    assert_eq!(by_verifier, (4, 0));
    let by_client = client
        .spot_check_batch(1, &data_root, 4, total_chunks)
        .await
        .unwrap();
    assert_eq!(by_client, (4, 0));
}

#[tokio::test]
async fn test_spot_check_returns_false_for_missing_data() {
    let url = start_test_provider().await;
    let mut client = make_client(url);

    let phantom = H256::from_slice(&[0xCC; 32]);
    let passed = client.spot_check(1, &phantom, 0, 1).await.unwrap();

    assert!(
        !passed,
        "spot check on a non-existent root should return false"
    );
}

// ============================================================================
// Bucket isolation
// ============================================================================

#[tokio::test]
async fn test_different_buckets_are_independent() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let root1 = client
        .upload(1, b"Bucket 1 data", ChunkingStrategy::default())
        .await
        .unwrap();
    client.commit(1, vec![root1]).await.unwrap();

    let root2 = client
        .upload(2, b"Bucket 2 data", ChunkingStrategy::default())
        .await
        .unwrap();
    client.commit(2, vec![root2]).await.unwrap();

    let c1 = client.get_commitment(1).await.unwrap();
    let c2 = client.get_commitment(2).await.unwrap();

    assert_eq!(c1.bucket_id, 1);
    assert_eq!(c2.bucket_id, 2);
    assert_ne!(c1.mmr_root, c2.mmr_root);
}

// ============================================================================
// Commitment and MMR proof
// ============================================================================

#[tokio::test]
async fn test_commitment_if_exists_is_none_for_an_unknown_bucket() {
    let url = start_test_provider().await;
    let client = make_client(url);
    assert!(client.get_commitment_if_exists(99).await.unwrap().is_none());
}

/// A provider that dropped the bucket answers 403 `no_agreement`. That must
/// stay an error: returning `None` would make the bucket look empty.
#[tokio::test]
async fn test_commitment_if_exists_errors_without_an_agreement() {
    let url = start_test_provider_without_agreement().await;
    let client = make_client(url);
    let result = client.get_commitment_if_exists(1).await;
    assert!(
        matches!(
            result,
            Err(ClientError::HttpStatus {
                request: "GET /commitment",
                status: 403
            })
        ),
        "got {result:?}"
    );
}

#[tokio::test]
async fn test_mmr_proof_of_last_leaf_verifies_against_commitment() {
    let url = start_test_provider().await;
    let client = make_client(url);

    let first = client
        .upload(1, b"first", ChunkingStrategy::default())
        .await
        .unwrap();
    let second = client
        .upload(1, b"second", ChunkingStrategy::default())
        .await
        .unwrap();
    client.commit(1, vec![first, second]).await.unwrap();

    let commitment = client
        .get_commitment_if_exists(1)
        .await
        .unwrap()
        .unwrap()
        .commitment();
    assert_eq!(commitment.leaf_count, 2);
    let proof = client.get_mmr_proof(1, &commitment, 1).await.unwrap();
    assert_eq!(proof.leaf.data_root, second);
    assert!(storage_primitives::verify_mmr_proof(proof, 1, &commitment));
}

// ============================================================================
// Non-power-of-two Merkle tree (odd-node promotion)
// ============================================================================

#[tokio::test]
async fn test_non_power_of_two_upload_matches_provider_root_and_verifies() {
    let url = start_test_provider().await;
    let client = make_client(url.clone());

    // Three chunks, so the last leaf has no sibling.
    let chunk_size = DEFAULT_CHUNK_SIZE as usize;
    let data: Vec<u8> = (0..chunk_size * 2 + 10).map(|i| (i % 251) as u8).collect();

    let data_root = client
        .upload(1, &data, ChunkingStrategy::default())
        .await
        .unwrap();

    let leaf_hashes: Vec<H256> = data
        .chunks(chunk_size)
        .map(storage_primitives::hash_leaf)
        .collect();
    assert_eq!(
        leaf_hashes.len(),
        3,
        "test data must produce a non-power-of-two chunk count"
    );

    assert_eq!(data_root, storage_primitives::merkle_root(&leaf_hashes));

    let commit = client.commit(1, vec![data_root]).await.unwrap();
    assert_eq!(commit.leaf_indices, vec![0]);

    // The client uploaded the internal nodes of the tree.
    let http = reqwest::Client::new();
    let mut stack = vec![data_root];
    let mut internal_count = 0;
    while let Some(hash) = stack.pop() {
        if let Node::Internal { left, right } = client.read_node(1, &hash).await.unwrap() {
            internal_count += 1;
            stack.extend([left, right]);
        }
    }
    assert!(internal_count > 0, "a 3-leaf tree must have internal nodes");

    // A proof for each leaf verifies against the client's root.
    for chunk_index in 0..leaf_hashes.len() as u64 {
        let proof_response: serde_json::Value = http
            .get(format!("{url}/chunk_proof"))
            .query(&[
                ("bucket_id", "1".to_string()),
                ("data_root", format!("{data_root:#x}")),
                ("chunk_index", chunk_index.to_string()),
            ])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        let chunk_hash: H256 = proof_response["chunk_hash"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();

        let proof: Vec<H256> = proof_response["proof"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().parse().unwrap())
            .collect();
        assert!(
            storage_primitives::verify_merkle_proof(
                chunk_hash,
                chunk_index,
                leaf_hashes.len() as u64,
                &proof,
                &data_root
            ),
            "chunk {chunk_index} proof must verify against the client's root"
        );
    }
}

// ============================================================================
// Prune, usage and stats
// ============================================================================

/// Upload and commit `n` distinct single-chunk payloads; returns the roots.
async fn commit_chunks(client: &storage_client::StorageUserClient, n: usize) -> Vec<H256> {
    let mut roots = Vec::new();
    for i in 0..n {
        let root = client
            .upload(
                1,
                format!("prune chunk {i}").as_bytes(),
                ChunkingStrategy::default(),
            )
            .await
            .unwrap();
        client.commit(1, vec![root]).await.unwrap();
        roots.push(root);
    }
    roots
}

#[tokio::test]
async fn test_prune_returns_the_post_prune_commitment() {
    let url = start_test_provider().await;
    let client = make_client(url);
    commit_chunks(&client, 3).await;

    let pruned = client.prune(1, 2).await.unwrap();

    assert_eq!(pruned.start_seq, 2);
    assert_eq!(pruned.leaf_count, 1);
}

#[tokio::test]
async fn test_prune_removes_the_pruned_leaf_from_the_commitment_range() {
    let url = start_test_provider().await;
    let client = make_client(url);
    commit_chunks(&client, 2).await;

    let before = client.get_commitment(1).await.unwrap();
    let pruned = client.prune(1, 1).await.unwrap();

    assert_ne!(pruned.mmr_root, before.mmr_root);
}

#[tokio::test]
async fn test_confirm_deletion_is_accepted_after_a_prune() {
    let url = start_test_provider().await;
    let client = make_client(url);
    commit_chunks(&client, 2).await;
    let pruned = client.prune(1, 1).await.unwrap();

    client.confirm_deletion(1, &pruned).await.unwrap();
}

#[tokio::test]
async fn test_confirm_deletion_rejects_an_unrecorded_mmr_root() {
    let url = start_test_provider().await;
    let client = make_client(url);
    commit_chunks(&client, 2).await;
    let mut pruned = client.prune(1, 1).await.unwrap();
    pruned.mmr_root = H256::repeat_byte(0xab);

    let err = client.confirm_deletion(1, &pruned).await.unwrap_err();

    assert!(
        matches!(err, ClientError::HttpStatus { status: 400, .. }),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn test_usage_counts_uploaded_bytes_and_reports_an_unsynced_quota() {
    let url = start_test_provider().await;
    let client = make_client(url);
    commit_chunks(&client, 1).await;

    let usage = client.usage(1).await.unwrap();

    assert_eq!(usage.bucket_id, 1);
    assert!(usage.used_bytes > 0);
    assert_eq!(usage.max_bytes, u64::MAX);
    assert!(!usage.quota_synced());
}

#[tokio::test]
async fn test_provider_stats_total_nodes_grows_after_an_upload() {
    let url = start_test_provider().await;
    let client = make_client(url);
    let before = client.provider_stats().await.unwrap();

    commit_chunks(&client, 1).await;
    let after = client.provider_stats().await.unwrap();

    assert!(after.total_nodes > before.total_nodes);
    assert!(after.total_bytes > before.total_bytes);
}
