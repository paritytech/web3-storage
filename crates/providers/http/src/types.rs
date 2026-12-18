// SPDX-License-Identifier: Apache-2.0

//! API types for the provider node.

use crate::error::Error;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use provider_storage::ChunkTreeNode;
use serde::{Deserialize, Serialize};
use sp_core::H256;
use storage_primitives::{AgreementId, BucketId, Commitment};

pub use provider_types::ProviderInfo;

// ─────────────────────────────────────────────────────────────────────────────
// Node Upload/Download Types
// ─────────────────────────────────────────────────────────────────────────────

/// Decode a `0x`-prefixed or bare hex hash. Returns `InvalidHash` if the hex is
/// invalid or the length is not 32 bytes.
pub(crate) fn decode_hash(hash: &str) -> Result<H256, Error> {
    hash.parse::<H256>().map_err(|e| Error::InvalidHash {
        expected: hash.to_string(),
        actual: e.to_string(),
    })
}

/// Request to upload a node: a chunk (`data`) or an internal node
/// (`children`). A request with both or neither is rejected.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadNodeRequest {
    /// Bucket this node belongs to
    pub bucket_id: BucketId,
    /// Base64-encoded chunk bytes
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    /// Left and right child hashes of an internal node
    #[serde(skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<String>>,
}

/// Response from uploading a node.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadNodeResponse {
    /// Hash the provider computed for the stored node: the chunk hash for a
    /// chunk, the hash of the two children for an internal node. The client
    /// compares it with its own.
    pub hash: H256,
}

/// Response from downloading a node: a chunk has `data`, an internal node has
/// `children`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadNodeResponse {
    pub hash: H256,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<H256>>,
}

impl DownloadNodeResponse {
    /// The wire form of `node`, which is stored under `hash`.
    pub fn new(hash: H256, node: &ChunkTreeNode) -> Self {
        let (data, children) = match node {
            ChunkTreeNode::Chunk(data) => (Some(BASE64.encode(data)), None),
            ChunkTreeNode::Internal { left, right } => (None, Some(vec![*left, *right])),
        };
        Self {
            hash,
            data,
            children,
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Existence Check Types
// ─────────────────────────────────────────────────────────────────────────────

/// Request to check existence of nodes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExistsRequest {
    pub bucket_id: BucketId,
    pub hashes: Vec<String>,
}

/// Response with existing and missing nodes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExistsResponse {
    pub exists: Vec<H256>,
    pub missing: Vec<H256>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Commit Types
// ─────────────────────────────────────────────────────────────────────────────

/// One provider signature, as every signing endpoint returns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSignature {
    /// SS58 account of the provider that signed.
    pub signer: String,
    /// `0x`-prefixed hex of the SCALE-encoded `MultiSignature`.
    pub signature: String,
}

/// Request to append data roots to the commitment `base`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitRequest {
    pub bucket_id: BucketId,
    /// This provider's primary agreement on the bucket. The provider signs
    /// the resulting commitment under this id.
    pub agreement_id: AgreementId,
    /// `MmrLeaf::leaf_version` of the new leaves.
    pub leaf_version: u8,
    /// Commitment the roots are appended to. The provider accepts only its
    /// current commitment for the bucket.
    pub base: Commitment,
    /// Data roots to append, in this order. Root `i` gets leaf index
    /// `base.leaf_count + i`.
    pub data_roots: Vec<String>,
}

/// Response from commit operation. It contains no commitment: the client
/// computes the commitment from `base` and its roots, and verifies the
/// signatures against it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitResponse {
    /// Signatures over the resulting commitment under the request's
    /// `agreement_id`.
    pub provider_signatures: Vec<ProviderSignature>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Read Types
// ─────────────────────────────────────────────────────────────────────────────

/// Query parameters for reading chunks.
#[derive(Debug, Clone, Deserialize)]
pub struct ReadQuery {
    pub bucket_id: BucketId,
    pub data_root: String,
    /// First byte to read.
    pub offset: u64,
    /// Bytes to read from `offset`.
    pub length: u64,
}

/// A chunk with its proof.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkWithProof {
    pub hash: H256,
    pub data: String,
    pub proof: Vec<H256>,
}

/// Response with chunks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadResponse {
    /// Index of the first chunk in `chunks`.
    pub start_chunk: u64,
    /// Number of chunks under the data root.
    pub chunk_count: u64,
    /// Whole chunks that cover the requested bytes, cut at the provider's
    /// limits.
    pub chunks: Vec<ChunkWithProof>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Commitment Types
// ─────────────────────────────────────────────────────────────────────────────

/// Query for getting commitment.
#[derive(Debug, Clone, Deserialize)]
pub struct CommitmentQuery {
    pub bucket_id: BucketId,
    /// This provider's primary agreement on the bucket.
    pub agreement_id: AgreementId,
}

/// Response with current commitment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitmentResponse {
    pub bucket_id: BucketId,
    /// The agreement named in the request. `provider_signatures` are over the
    /// commitment under this id.
    pub agreement_id: AgreementId,
    pub mmr_root: H256,
    pub start_seq: u64,
    pub leaf_count: u64,
    pub provider_signatures: Vec<ProviderSignature>,
}

/// Query for `GET /checkpoint-signature`.
#[derive(Debug, Clone, Deserialize)]
pub struct CheckpointSignatureQuery {
    pub bucket_id: BucketId,
    /// This provider's primary agreement on the bucket.
    pub agreement_id: AgreementId,
    /// `start_seq` of the bucket's on-chain snapshot. Given together with
    /// `prev_leaf_count`, or not at all.
    pub prev_start_seq: Option<u64>,
    /// `leaf_count` of the bucket's on-chain snapshot.
    pub prev_leaf_count: Option<u64>,
}

/// Response with checkpoint-compatible signature (signs with real leaf_count).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointSignatureResponse {
    pub bucket_id: BucketId,
    /// The agreement named in the request. `provider_signatures` are over the
    /// commitment under this id.
    pub agreement_id: AgreementId,
    pub mmr_root: H256,
    pub start_seq: u64,
    pub leaf_count: u64,
    pub provider_signatures: Vec<ProviderSignature>,
    /// Proof that the MMR of the request's `prev_*` snapshot is a prefix of
    /// this commitment's MMR. Present when the snapshot has this `start_seq`
    /// and `0 < prev_leaf_count < leaf_count`: the case in which `checkpoint`
    /// needs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consistency_proof: Option<storage_primitives::MmrConsistencyProof>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Proof Types
// ─────────────────────────────────────────────────────────────────────────────

/// Query for `GET /mmr_proof`: the leaf at `leaf_index`, counted from
/// `start_seq`, in the MMR of the commitment `(mmr_root, start_seq,
/// leaf_count)`.
#[derive(Debug, Clone, Deserialize)]
pub struct MmrProofQuery {
    pub bucket_id: BucketId,
    pub leaf_index: u64,
    pub mmr_root: H256,
    pub start_seq: u64,
    pub leaf_count: u64,
}

/// Query for chunk proof.
#[derive(Debug, Clone, Deserialize)]
pub struct ChunkProofQuery {
    pub bucket_id: BucketId,
    pub data_root: String,
    pub chunk_index: u64,
}

/// Chunk proof response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkProofResponse {
    pub chunk_hash: H256,
    /// Base64-encoded chunk data (included for challenge responses)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chunk_data: Option<String>,
    /// Sibling hashes from the chunk up to `data_root`.
    pub proof: Vec<H256>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Delete Types
// ─────────────────────────────────────────────────────────────────────────────

/// Request to delete data (admin only).
///
/// Authorization is carried in the `Authorization` header (`Web3Storage …`,
/// verified against the bucket's Admin members), not in the body.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteRequest {
    pub bucket_id: BucketId,
    /// This provider's primary agreement on the bucket. The provider signs
    /// the resulting commitment under this id.
    pub agreement_id: AgreementId,
    pub new_start_seq: u64,
}

/// Response from delete operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteResponse {
    pub mmr_root: H256,
    pub start_seq: u64,
    pub leaf_count: u64,
    /// Signatures over the resulting commitment under the request's
    /// `agreement_id`.
    pub provider_signatures: Vec<ProviderSignature>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Health/Info Types
// ─────────────────────────────────────────────────────────────────────────────

/// Provider info response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InfoResponse {
    /// `healthy` whenever the node answers.
    pub status: String,
    /// Release version and commit of the node binary.
    pub version: String,
    /// `MmrLeaf::leaf_version` values `/commit` accepts.
    pub leaf_versions: Vec<u8>,
    pub provider_id: String,
    pub provider_registration_info: Option<ProviderInfo>,
    /// Readiness of the signing-bound endpoints (e.g. `/negotiate`). A
    /// provider can be registered and accepting agreements yet still reject
    /// `/negotiate` if these are not all `true`.
    pub readiness: ProviderReadiness,
}

/// Readiness flags for signing-bound endpoints, surfaced via `/info` so the
/// reason `/negotiate` is unavailable can be diagnosed without reading logs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderReadiness {
    /// A signing keypair is configured (node started with `--keyfile`).
    pub signing_configured: bool,
    /// On-chain provider registration info has been loaded.
    pub provider_info_loaded: bool,
}

/// Health check response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthResponse {
    /// `healthy` whenever the node answers.
    pub status: String,
    /// Release version and commit of the node binary.
    pub version: String,
}

// ─────────────────────────────────────────────────────────────────────────────
// Replica Sync Types
// ─────────────────────────────────────────────────────────────────────────────

/// Query for MMR peaks: of the commitment `(mmr_root, start_seq,
/// leaf_count)`, or of the bucket's current MMR without one. The three are
/// given together or not at all.
#[derive(Debug, Clone, Deserialize)]
pub struct MmrPeaksQuery {
    pub bucket_id: BucketId,
    pub mmr_root: Option<H256>,
    pub start_seq: Option<u64>,
    pub leaf_count: Option<u64>,
}

/// Response with MMR peaks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MmrPeaksResponse {
    pub bucket_id: BucketId,
    pub mmr_root: H256,
    pub peaks: Vec<H256>,
}

/// Request to fetch multiple nodes of a bucket. Like `GET /node`, the hash is
/// the read capability (see the read-access rules in the design doc's
/// "Bucket Visibility & Access").
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchNodesRequest {
    pub bucket_id: BucketId,
    pub hashes: Vec<String>,
}

/// Response with fetched nodes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchNodesResponse {
    pub nodes: Vec<DownloadNodeResponse>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Replica Sync Coordinator Types
// ─────────────────────────────────────────────────────────────────────────────

/// Query for historical roots.
#[derive(Debug, Clone, Deserialize)]
pub struct HistoricalRootsQuery {
    pub bucket_id: BucketId,
}

/// Response with current and historical roots.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoricalRootsResponse {
    pub bucket_id: BucketId,
    /// Current MMR root (position 0).
    pub current_root: H256,
    /// Historical roots (positions 1-6).
    pub historical_roots: [String; 6],
    /// Block number of the snapshot.
    pub snapshot_block: u64,
}

/// Query for bucket sync status.
#[derive(Debug, Clone, Deserialize)]
pub struct BucketSyncStatusQuery {
    pub bucket_id: BucketId,
}

/// Response with bucket sync status.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BucketSyncStatusResponse {
    pub bucket_id: BucketId,
    /// Local MMR root.
    pub local_mmr_root: H256,
    /// Local leaf count.
    pub local_leaf_count: u64,
    /// Block number of last sync (if any).
    pub last_sync_block: Option<u64>,
    /// Whether sync is in progress.
    pub syncing: bool,
}

/// Request to force sync a bucket.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForceSyncRequest {
    pub bucket_id: BucketId,
}

/// Response from force sync.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForceSyncResponse {
    pub bucket_id: BucketId,
    pub queued: bool,
    pub message: String,
}

/// Response with overall replica sync coordinator status.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplicaSyncCoordinatorStatusResponse {
    /// Whether coordinator is running.
    pub running: bool,
    /// Whether coordinator is paused.
    pub paused: bool,
    /// Number of active sync operations.
    pub active_syncs: usize,
    /// Buckets being tracked as replica.
    pub tracked_buckets: Vec<BucketId>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_hash_accepts_32_bytes_with_or_without_prefix() {
        let hex = "ab".repeat(32);
        assert_eq!(decode_hash(&hex).unwrap(), H256::repeat_byte(0xab));
        assert_eq!(
            decode_hash(&format!("0x{hex}")).unwrap(),
            H256::repeat_byte(0xab)
        );
        for bad in ["ab".repeat(31), "ab".repeat(33), "zz".repeat(32)] {
            assert!(matches!(decode_hash(&bad), Err(Error::InvalidHash { .. })));
        }
    }
}
