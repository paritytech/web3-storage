// SPDX-License-Identifier: Apache-2.0

//! Shared primitives for Scalable Web3 Storage
//!
//! This crate contains types and structures shared between the on-chain pallet
//! and off-chain provider node.
//!
//! The [`multiaddr`] module is for off-chain code only: the provider node and
//! `storage-client`. It requires the `std` feature.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::vec::Vec;
use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use core::fmt::Debug;
use primitive_types::H256;
use scale_info::TypeInfo;

pub mod agreement_term;
pub mod merkle;
pub mod mmr;
#[cfg(feature = "std")]
pub mod multiaddr;

pub use agreement_term::*;
pub use merkle::*;
pub use mmr::{
    bag_peaks, verify_mmr_proof, MmrLeaf, MmrProof, StorageMerge, LEAF_VERSION,
    SUPPORTED_LEAF_VERSIONS,
};

/// Bucket ID is a stable, unique identifier (not an index into a collection).
/// Using u64 ensures IDs never get reused even if buckets are deleted.
pub type BucketId = u64;

/// Agreement ID, unique within a bucket. The pair `(BucketId, AgreementId)`
/// identifies an agreement on one chain. An id is never reused, so a
/// commitment signed for an ended agreement cannot verify for a later one.
#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
    Debug,
    Default,
)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
pub struct AgreementId(pub u32);

/// Chunk size of leaf version 1, 256 KiB (see `MmrLeaf::chunk_size`). Every
/// chunk of a version 1 data root has this size, except the last, which can be
/// shorter. The provider rejects a larger chunk on upload and replica sync.
pub const DEFAULT_CHUNK_SIZE: u32 = 256 * 1024;

/// Prime numbers used for historical root bucketing.
/// These provide logarithmic time coverage for replica sync validation.
pub const HISTORICAL_ROOT_PRIMES: [u32; 6] = [3, 7, 11, 23, 47, 113];

// ─────────────────────────────────────────────────────────────────────────────
// Roles and Membership
// ─────────────────────────────────────────────────────────────────────────────

/// Role within a bucket determining access permissions.
#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
    Debug,
)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Role {
    /// Can modify members, manage settings, delete data (if not frozen)
    Admin,
    /// Can append data
    Writer,
    /// Can read data (for private buckets)
    Reader,
}

/// Whether primaries serve reads to anyone, or only to members.
///
/// The members-only restriction of `Private` is a cooperative request to
/// honest primaries, not on-chain-enforced; replicas serve everyone
/// regardless. On-chain, `Private` restricts primary challenges to bucket
/// members and primary-agreement owners.
#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    Default,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
    Debug,
)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Visibility {
    /// Primaries serve reads to anyone.
    Public,
    /// Primaries serve reads only to members (Admin/Writer/Reader). The
    /// fail-safe default: creation surfaces that omit the choice must
    /// protect data, not expose it.
    #[default]
    Private,
}

// ─────────────────────────────────────────────────────────────────────────────
// Agreement Types
// ─────────────────────────────────────────────────────────────────────────────

/// Action to take when ending an agreement.
#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
    Debug,
)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EndAction {
    /// Pay the provider the whole locked payment.
    Pay,
    /// Burn the whole locked payment. The caller also pays the burn premium
    /// from its free balance.
    Burn,
}

// ─────────────────────────────────────────────────────────────────────────────
// Commitment Types
// ─────────────────────────────────────────────────────────────────────────────

/// The `(mmr_root, start_seq, leaf_count)` triplet that identifies an MMR
/// commitment over a contiguous range of leaves.
///
/// [`CommitmentPayload`] contains it, and the pallet stores it in
/// `BucketSnapshot`, `ReplicaSyncRecord`, `Challenge` and
/// `Bucket::historical_roots`. `checkpoint` and `challenge_offchain` take it
/// as one argument.
#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
    Debug,
    Default,
)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Commitment {
    /// Root of the MMR containing all data_roots.
    pub mmr_root: H256,
    /// Sequence number of the first leaf covered by this commitment.
    pub start_seq: u64,
    /// Number of leaves covered by this commitment.
    pub leaf_count: u64,
}

impl Commitment {
    /// Get the canonical range end (exclusive).
    pub fn range_end(&self) -> u64 {
        self.start_seq.saturating_add(self.leaf_count)
    }

    /// Check if a sequence number is within this commitment's range.
    pub fn contains_seq(&self, seq: u64) -> bool {
        seq >= self.start_seq && seq < self.range_end()
    }

    /// Whether this commitment may replace `current` as a bucket's snapshot.
    /// The start never moves back. With the same start, the end must move
    /// forward. A deletion moves the start forward and keeps the end, so with
    /// a later start the end must not move back.
    // DRIFT-033: the design accepts an identical commitment, an append with a verified
    // `MmrConsistencyProof`, or a deletion that starts exactly at the snapshot's end; it rejects
    // overflow and a wrong empty root (`checkpoint` in the implementation doc). The pallet's
    // `checkpoint` already requires an admin for a later `start_seq`.
    // Proposal: change the code (#721, open, covers all but the deletion start at the snapshot's
    // end, which needs DRIFT-050).
    pub fn moves_forward_from(&self, current: &Commitment) -> bool {
        if self.start_seq == current.start_seq {
            self.range_end() > current.range_end()
        } else {
            self.start_seq > current.start_seq && self.range_end() >= current.range_end()
        }
    }
}

/// The `(leaf_index, chunk_index)` pair identifying the exact chunk a challenge
/// targets: which leaf within the MMR, and which chunk within that leaf's data.
///
/// A position, distinct from [`Commitment`] (which is a *range*) — grouped so
/// the challenge extrinsics and the stored `Challenge` pass one value instead
/// of two loose `u64`s.
#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
    Debug,
    Default,
)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ChunkLocation {
    /// Index of the challenged leaf within the MMR.
    pub leaf_index: u64,
    /// Index of the challenged chunk within the leaf's data.
    pub chunk_index: u64,
}

/// Payload that providers sign to commit to bucket state.
///
/// A signature over it verifies only on the chain with `genesis_hash` and
/// only for the agreement `agreement_id`.
#[derive(
    Clone, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen, Debug,
)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CommitmentPayload {
    /// Version of this payload's layout, [`Self::CURRENT_VERSION`].
    pub version: u8,
    /// Genesis hash of the chain the commitment is for. The signer uses its
    /// chain's hash and the pallet uses its own.
    pub genesis_hash: H256,
    /// Reference to on-chain bucket
    pub bucket_id: BucketId,
    /// Agreement the commitment is made under.
    pub agreement_id: AgreementId,
    /// MMR commitment being signed over (root + covered leaf range).
    pub commitment: Commitment,
}

impl CommitmentPayload {
    /// Version of the payload's layout. It changes with every layout
    /// change, so a signature over one layout does not verify for another.
    pub const CURRENT_VERSION: u8 = 2;

    /// Create a new commitment payload
    pub fn new(
        genesis_hash: H256,
        bucket_id: BucketId,
        agreement_id: AgreementId,
        commitment: Commitment,
    ) -> Self {
        Self {
            version: Self::CURRENT_VERSION,
            genesis_hash,
            bucket_id,
            agreement_id,
            commitment,
        }
    }

    /// Get the canonical range end (exclusive)
    pub fn range_end(&self) -> u64 {
        self.commitment.range_end()
    }

    /// Check if a sequence number is within this commitment's range
    pub fn contains_seq(&self, seq: u64) -> bool {
        self.commitment.contains_seq(seq)
    }
}

/// Payload that a replica signs for `confirm_replica_sync` to attest which
/// roots it has. Chain and agreement binding as in [`CommitmentPayload`].
#[derive(
    Clone, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen, Debug,
)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ReplicaSyncPayload {
    /// Version of this payload's layout, [`Self::CURRENT_VERSION`].
    pub version: u8,
    /// Genesis hash of the chain the confirmation is for.
    pub genesis_hash: H256,
    /// The bucket the replica agreement is for.
    pub bucket_id: BucketId,
    /// The replica agreement's id.
    pub agreement_id: AgreementId,
    /// `[current, pos0, pos1, pos2, pos3, pos4, pos5]`; `Some` for the roots
    /// the replica has.
    pub roots: [Option<H256>; 7],
}

impl ReplicaSyncPayload {
    /// Version of the payload's layout, as for [`CommitmentPayload`].
    pub const CURRENT_VERSION: u8 = 1;

    /// Create a new replica sync payload
    pub fn new(
        genesis_hash: H256,
        bucket_id: BucketId,
        agreement_id: AgreementId,
        roots: [Option<H256>; 7],
    ) -> Self {
        Self {
            version: Self::CURRENT_VERSION,
            genesis_hash,
            bucket_id,
            agreement_id,
            roots,
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Hashing Utilities
// ─────────────────────────────────────────────────────────────────────────────

/// Compute blake2b-256 hash of data.
///
/// In the runtime this calls the host function, which is faster than hashing
/// in wasm. Native code hashes directly and needs no externalities.
pub fn blake2_256(data: &[u8]) -> H256 {
    #[cfg(substrate_runtime)]
    return sp_io::hashing::blake2_256(data).into();
    #[cfg(not(substrate_runtime))]
    sp_crypto_hashing::blake2_256(data).into()
}

/// Prefix of a Merkle leaf preimage: a chunk, an MMR leaf or a metadata entry.
const LEAF_PREFIX: u8 = 0x00;
/// Prefix of an internal Merkle node preimage.
const NODE_PREFIX: u8 = 0x01;
/// Prefix of the preimage that combines two MMR peaks.
pub(crate) const PEAK_PREFIX: u8 = 0x02;

/// Hash a Merkle leaf: `blake2_256(0x00 ++ data)`.
///
/// Leaves and internal nodes use different prefixes, so the bytes of an
/// internal node never hash to the same value as a leaf.
// DRIFT-047: the design has one prefix per hash kind (`0x00`..`0x05`), `mmr_root = blake2_256(0x05
// ++ start_seq ++ leaf_count ++ bag_peaks)` and bounded proof lists ("Hash Prefixes", "MMR
// Proof"). Proposal: change the code.
pub fn hash_leaf(data: &[u8]) -> H256 {
    let mut preimage = Vec::with_capacity(1 + data.len());
    preimage.push(LEAF_PREFIX);
    preimage.extend_from_slice(data);
    blake2_256(&preimage)
}

/// Hash two children into an internal Merkle node:
/// `blake2_256(0x01 ++ left ++ right)`.
pub fn hash_children(left: H256, right: H256) -> H256 {
    hash_pair(NODE_PREFIX, left, right)
}

/// `blake2_256(prefix ++ left ++ right)`.
pub(crate) fn hash_pair(prefix: u8, left: H256, right: H256) -> H256 {
    let mut data = [0u8; 65];
    data[0] = prefix;
    data[1..33].copy_from_slice(left.as_bytes());
    data[33..].copy_from_slice(right.as_bytes());
    blake2_256(&data)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `BucketTarget` replaced `Option<BucketId>` in `AgreementTerms` without
    /// changing the SCALE encoding, so quotes signed before the change still
    /// verify and `transaction_version` did not change.
    #[test]
    fn bucket_target_encodes_like_option_bucket_id() {
        assert_eq!(BucketTarget::New.encode(), None::<BucketId>.encode());
        assert_eq!(
            BucketTarget::Existing(5).encode(),
            Some(5 as BucketId).encode()
        );
    }

    #[test]
    fn test_commitment_payload_range() {
        let payload = CommitmentPayload::new(
            H256::zero(),
            1,
            AgreementId(0),
            Commitment {
                mmr_root: H256::zero(),
                start_seq: 10,
                leaf_count: 5,
            },
        );

        assert_eq!(payload.range_end(), 15);
        assert!(!payload.contains_seq(9));
        assert!(payload.contains_seq(10));
        assert!(payload.contains_seq(14));
        assert!(!payload.contains_seq(15));
    }

    /// Off-chain signers and the pallet must encode this payload identically
    /// or no signature verifies, so pin the exact bytes.
    #[test]
    fn commitment_payload_encoding_is_byte_identical() {
        let payload = CommitmentPayload::new(
            H256::repeat_byte(0xaa),
            1,
            AgreementId(7),
            Commitment {
                mmr_root: H256::zero(),
                start_seq: 10,
                leaf_count: 5,
            },
        );

        let mut expected = alloc::vec![2u8]; // version
        expected.extend_from_slice(&[0xaa; 32]); // genesis_hash
        expected.extend_from_slice(&1u64.to_le_bytes()); // bucket_id
        expected.extend_from_slice(&7u32.to_le_bytes()); // agreement_id
        expected.extend_from_slice(&[0u8; 32]); // mmr_root (H256::zero)
        expected.extend_from_slice(&10u64.to_le_bytes()); // start_seq
        expected.extend_from_slice(&5u64.to_le_bytes()); // leaf_count

        assert_eq!(payload.encode(), expected);
    }

    /// Same reason as for `CommitmentPayload`: the replica and the pallet
    /// must encode identical bytes.
    #[test]
    fn replica_sync_payload_encoding_is_byte_identical() {
        let mut roots = [None; 7];
        roots[0] = Some(H256::repeat_byte(0xbb));
        let payload = ReplicaSyncPayload::new(H256::repeat_byte(0xaa), 1, AgreementId(7), roots);

        let mut expected = alloc::vec![1u8]; // version
        expected.extend_from_slice(&[0xaa; 32]); // genesis_hash
        expected.extend_from_slice(&1u64.to_le_bytes()); // bucket_id
        expected.extend_from_slice(&7u32.to_le_bytes()); // agreement_id
        expected.push(1); // roots[0]: Some
        expected.extend_from_slice(&[0xbb; 32]);
        expected.extend_from_slice(&[0u8; 6]); // roots[1..]: None

        assert_eq!(payload.encode(), expected);
    }

    #[test]
    fn test_blake2_256() {
        let data = b"hello world";
        let hash = blake2_256(data);
        assert_ne!(hash, H256::zero());

        // Same input should produce same output
        let hash2 = blake2_256(data);
        assert_eq!(hash, hash2);

        // Different input should produce different output
        let hash3 = blake2_256(b"hello world!");
        assert_ne!(hash, hash3);
    }

    fn h(hex: &str) -> H256 {
        hex.parse().unwrap()
    }

    /// Expected values come from an independent blake2b-256 computation over
    /// the documented preimages. The TypeScript package asserts the same
    /// leaf, node and root values.
    mod golden_vectors {
        use super::*;

        const LEAF_EMPTY: &str = "03170a2e7597b7b7e3d84c05391d139a62b157e78786d8c082f29dcf4c111314";
        const LEAF_ABC: &str = "4b44b5a5f9e6fafead231e4d609a8e88053a6053c087b68e24e31faf0fb8dfe7";
        const LEAF_A: &str = "7234082e1dd0b5ec0acd71875d61c9f374af30c100bc4de7aa4eb3f15bbed686";
        const LEAF_B: &str = "b3d5dedf654e9fc853bdc5daf79330c5a1eaf2b910f2a36c72ef8ea999ccf953";
        const LEAF_C: &str = "960259f5c0885e7b7967cc25158bc9069db1ca8222e7beffdfffe5dea0297966";
        const NODE_AB: &str = "ee616625a590167bc4b3dc703ab4f3f2ddecbee6b9d05fee9281f02046e6082e";
        const ROOT_3_CHUNKS: &str =
            "17321db51c1ef3ec1f77e271aa300b4e5c6091708bcba37e46025774a26142ee";
        const MMR_LEAF: &str = "3a6da5f01fed323d1107f30c59b90bfb7c8a14a83a6a2db452b88cb1ecd21f5e";

        #[test]
        fn leaf_hash_uses_the_leaf_prefix() {
            assert_eq!(hash_leaf(b""), h(LEAF_EMPTY));
            assert_eq!(hash_leaf(b"abc"), h(LEAF_ABC));
            assert_ne!(hash_leaf(b"abc"), blake2_256(b"abc"));
        }

        #[test]
        fn node_hash_uses_the_node_prefix() {
            assert_eq!(hash_children(h(LEAF_A), h(LEAF_B)), h(NODE_AB));
        }

        #[test]
        fn three_chunk_root_moves_the_odd_leaf_up() {
            let left = hash_children(h(LEAF_A), h(LEAF_B));
            assert_eq!(hash_children(left, h(LEAF_C)), h(ROOT_3_CHUNKS));
            assert_eq!(
                merkle_root(&[h(LEAF_A), h(LEAF_B), h(LEAF_C)]),
                h(ROOT_3_CHUNKS)
            );
        }

        #[test]
        fn mmr_leaf_hash_covers_the_encoded_leaf() {
            let leaf = MmrLeaf {
                leaf_version: LEAF_VERSION,
                data_root: H256::repeat_byte(0x11),
                data_size: 1,
            };
            assert_eq!(hash_leaf(&leaf.encode()), h(MMR_LEAF));
        }
    }

    #[test]
    fn internal_node_bytes_do_not_verify_as_a_chunk() {
        // Four chunks: root = H(H(l0, l1), H(l2, l3)).
        let leaves: Vec<H256> = (0u8..4).map(|i| hash_leaf(&[i])).collect();
        let left = hash_children(leaves[0], leaves[1]);
        let right = hash_children(leaves[2], leaves[3]);
        let root = hash_children(left, right);

        // The honest proof for chunk 0 verifies.
        assert!(verify_merkle_proof(
            leaves[0],
            0,
            4,
            &[leaves[1], right],
            &root
        ));

        // The bytes of `left` presented as chunk data with one sibling. A
        // count of 2 makes one sibling the right length, so only the prefix
        // rejects the proof.
        let mut node_bytes = leaves[0].as_bytes().to_vec();
        node_bytes.extend_from_slice(leaves[1].as_bytes());
        assert!(!verify_merkle_proof(
            hash_leaf(&node_bytes),
            0,
            2,
            &[right],
            &root
        ));
    }
}
