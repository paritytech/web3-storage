// SPDX-License-Identifier: Apache-2.0

//! On-disk record types shared by every [`StorageBackend`] implementation.
//!
//! [`StorageBackend`]: super::StorageBackend

use crate::error::Error;
use codec::{Decode, Encode};
use sp_core::H256;
use std::collections::BTreeMap;
use storage_primitives::{hash_children, MmrLeaf, DEFAULT_CHUNK_SIZE};

/// Version of the on-disk encoding of the records in this module. Version 2
/// changed [`RefcountEntry::bytes`] of an internal node from 64 to the chunk
/// bytes under the node. Version 3 added [`BucketState::forks`] and
/// [`PrunedRange::forks`].
pub const FORMAT_VERSION: u32 = 3;

/// Bytes an internal node counts against the bucket quota: two child hashes.
pub const INTERNAL_NODE_SIZE: u64 = 2 * H256::len_bytes() as u64;

/// One pruned-but-not-yet-erased leaf range: the retention stash keeping
/// challenges over the range provable until erasure is permitted.
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub struct PrunedRange {
    /// Global sequence number of `leaves[0]`.
    pub first_seq: u64,
    /// The removed leaves, contiguous from `first_seq`.
    pub leaves: Vec<MmrLeaf>,
    /// The start_seq this prune advanced the bucket to.
    pub new_start_seq: u64,
    /// The forks of a condemned bucket. They are not part of the sequence
    /// history; erasing the range also erases the leaves each fork counts.
    pub forks: Vec<Fork>,
}

/// An admin-signed deletion authorization: the durable evidence for the
/// on-chain `Deleted` challenge defense. Kept after the bytes are erased —
/// it is what makes the erasure permanently defensible.
#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
pub struct DeletionReceipt {
    /// The post-prune MMR root the admin signed.
    pub mmr_root: H256,
    /// The start_seq the deletion advanced the bucket to.
    pub new_start_seq: u64,
    /// The admin account that signed the deletion authorization.
    pub admin: sp_core::crypto::AccountId32,
    /// The admin's signature over the deletion `CommitmentPayload`.
    pub signature: sp_runtime::MultiSignature,
}

/// The leaves of an MMR the provider signed a commitment on, other than the
/// bucket's current MMR ([`BucketState::leaves`]).
///
/// Each leaf adds one reference to every node of its chunk tree. A prefix
/// that MMRs share adds these references once, so a fork counts only the
/// leaves from `own_from` on.
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub struct Fork {
    /// Sequence number of `leaves[0]`.
    pub start_seq: u64,
    /// Every leaf of the MMR, oldest first.
    pub leaves: Vec<MmrLeaf>,
    /// Peaks of the MMR over `leaves`, left to right.
    pub peaks: Vec<H256>,
    /// Index of the first leaf whose references this fork counts.
    pub own_from: u64,
}

/// Per-bucket state a backend persists: the bucket's MMR, its quota usage,
/// and its deletion lifecycle (stash, receipts, condemnation).
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub struct BucketState {
    /// Root of the MMR over `leaves`.
    pub mmr_root: H256,
    /// Peaks of the MMR over `leaves`, left to right. `mmr_root` is their bag.
    pub peaks: Vec<H256>,
    /// Sequence number of `leaves[0]`; advances as `delete_before` prunes.
    pub start_seq: u64,
    /// MMR leaves still retained, oldest first.
    pub leaves: Vec<MmrLeaf>,
    /// Bytes of node data charged against the quota.
    pub used_bytes: u64,
    /// Number of nodes this bucket stored.
    pub node_count: u64,
    /// Quota agreed on-chain for this bucket.
    pub max_bytes: u64,
    /// Pruned-but-not-yet-erased leaf ranges (the pending-erasure queue).
    pub pruned: Vec<PrunedRange>,
    /// Admin-signed deletion receipts keyed by `new_start_seq` (one per
    /// prune point), kept even after their ranges are erased — permanent
    /// evidence for the on-chain `Deleted` defense.
    pub deletion_receipts: BTreeMap<u64, DeletionReceipt>,
    /// Set when the bucket was deleted on-chain (or the agreement ended).
    /// The bucket row is removed once `leaves` and `pruned` are both empty.
    pub condemned: bool,
    /// The other MMRs the provider signed commitments on: commits on an
    /// earlier commitment than the current one. `/commit` makes the MMR it
    /// appends to the current one and moves the previous current MMR here.
    pub forks: Vec<Fork>,
}

impl BucketState {
    /// An empty bucket with the given quota.
    pub fn new(max_bytes: u64) -> Self {
        Self {
            mmr_root: H256::zero(),
            peaks: Vec::new(),
            start_seq: 0,
            leaves: Vec::new(),
            used_bytes: 0,
            node_count: 0,
            max_bytes,
            pruned: Vec::new(),
            deletion_receipts: BTreeMap::new(),
            condemned: false,
            forks: Vec::new(),
        }
    }

    /// Number of MMR leaves currently retained.
    pub fn leaf_count(&self) -> u64 {
        self.leaves.len() as u64
    }
}

/// A node in a bucket's content-addressed chunk tree: a leaf chunk, or an
/// internal node over exactly two children.
///
/// A chunk carries its data and an internal node carries only its two child
/// hashes, so a node is exactly one of the two.
#[derive(Debug, Clone, PartialEq, Encode, Decode)]
pub enum ChunkTreeNode {
    /// Leaf: hash = hash_leaf(data) = blake2_256(0x00 ++ data)
    Chunk(Vec<u8>),
    /// Internal: hash = hash_children(left, right) = blake2_256(0x01 ++ left ++ right)
    Internal {
        /// Left child.
        left: H256,
        /// Right child.
        right: H256,
    },
}

impl ChunkTreeNode {
    /// Build a node from the `data` or the `children` a peer sent.
    ///
    /// `data` alone is a chunk of at most `DEFAULT_CHUNK_SIZE` bytes. `children`
    /// alone is an internal node over exactly two child hashes. Both or neither
    /// is `InvalidNode`.
    pub fn from_wire(data: Option<Vec<u8>>, children: Option<Vec<H256>>) -> Result<Self, Error> {
        match (data, children) {
            (Some(data), None) => {
                if data.len() > DEFAULT_CHUNK_SIZE as usize {
                    return Err(Error::ChunkTooLarge {
                        size: data.len() as u64,
                    });
                }
                Ok(Self::Chunk(data))
            }
            (None, Some(children)) => {
                let count = children.len();
                let [left, right]: [H256; 2] = children
                    .try_into()
                    .map_err(|_| Error::InvalidChildCount(count))?;
                Ok(Self::Internal { left, right })
            }
            _ => Err(Error::InvalidNode),
        }
    }

    /// Bytes this node counts against the bucket quota: the data length for a
    /// chunk, 64 (two child hashes) for an internal node.
    pub fn size(&self) -> u64 {
        match self {
            Self::Chunk(data) => data.len() as u64,
            Self::Internal { .. } => INTERNAL_NODE_SIZE,
        }
    }

    /// This node's content hash.
    pub fn hash(&self) -> H256 {
        match self {
            Self::Chunk(data) => storage_primitives::hash_leaf(data),
            Self::Internal { left, right } => hash_children(*left, *right),
        }
    }
}

/// Whether a stored node is a chunk or an internal node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
pub enum NodeKind {
    /// A leaf chunk.
    Chunk,
    /// An internal node over two children.
    Internal,
}

/// What a backend records about a node besides its body: three little-endian
/// u64s and a one-byte kind, 25 bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
pub struct RefcountEntry {
    /// How many paths from committed leaves, live or stashed, across all
    /// buckets, reach the node. Commit adds one per path and erasure subtracts
    /// one per path; at zero, erasure deletes the node and this row.
    pub count: u64,
    /// The bucket charged for the node when it was first stored. When erasure
    /// deletes the node, it subtracts [`Self::charge`] from this bucket's `used_bytes`
    /// and 1 from its `node_count`.
    pub charged_bucket: u64,
    /// Bytes of chunk data under the node: the data length for a chunk, the
    /// sum of the two children's `bytes` for an internal node. `store_node`
    /// accepts an internal node from its children's `bytes`, and a commit
    /// writes a root's `bytes` into the leaf as `data_size`.
    pub bytes: u64,
    /// Chunk or internal node.
    pub kind: NodeKind,
}

impl RefcountEntry {
    /// Bytes charged against the bucket quota for the node: the data length
    /// for a chunk, [`INTERNAL_NODE_SIZE`] for an internal node.
    pub fn charge(&self) -> u64 {
        match self.kind {
            NodeKind::Chunk => self.bytes,
            NodeKind::Internal => INTERNAL_NODE_SIZE,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codec::DecodeAll;
    use storage_primitives::LEAF_VERSION;

    /// Pins the exact bytes these records encode to. A failure here means
    /// existing provider databases can no longer be decoded - bump
    /// `FORMAT_VERSION`.
    ///
    /// The raw keys and values a backend writes around them are pinned by that
    /// backend, e.g. `rocksdb::tests::on_disk_bytes`.
    mod compatibility_tests {
        use super::*;

        /// `value` must encode exactly to the `golden` hex, and the golden
        /// bytes must decode back to `value`.
        fn assert_golden<T: Encode + DecodeAll + PartialEq + std::fmt::Debug>(
            value: T,
            golden: &str,
        ) {
            let encoded = value.encode();
            assert_eq!(
                array_bytes::bytes2hex("", &encoded),
                golden,
                "encoding changed"
            );
            let bytes = array_bytes::hex2bytes(golden).unwrap();
            assert_eq!(T::decode_all(&mut &bytes[..]).unwrap(), value);
        }

        #[test]
        fn bucket_state() {
            assert_golden(
                BucketState {
                    mmr_root: H256::repeat_byte(0xab),
                    peaks: vec![H256::repeat_byte(0xef)],
                    start_seq: 7,
                    leaves: vec![MmrLeaf {
                        leaf_version: LEAF_VERSION,
                        data_root: H256::repeat_byte(0xcd),
                        data_size: 111,
                    }],
                    used_bytes: 999,
                    node_count: 5,
                    max_bytes: 1_000_000,
                    pruned: Vec::new(),
                    deletion_receipts: BTreeMap::new(),
                    condemned: false,
                    forks: vec![Fork {
                        start_seq: 3,
                        leaves: vec![MmrLeaf {
                            leaf_version: LEAF_VERSION,
                            data_root: H256::repeat_byte(0x12),
                            data_size: 10,
                        }],
                        peaks: vec![H256::repeat_byte(0x34)],
                        own_from: 1,
                    }],
                },
                concat!(
                    // mmr_root: H256 (0xab * 32)
                    "abababababababababababababababababababababababababababababababab",
                    // peaks: Vec<H256>, compact length 1, then the peak (0xef * 32)
                    "04",
                    "efefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefef",
                    // start_seq: u64 = 7 (little-endian)
                    "0700000000000000",
                    // leaves: Vec<MmrLeaf>, compact length 1
                    "04",
                    // leaves[0]: leaf_version = 1, data_root (0xcd * 32), data_size = 111
                    "01",
                    "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd",
                    "6f00000000000000",
                    // used_bytes: u64 = 999
                    "e703000000000000",
                    // node_count: u64 = 5
                    "0500000000000000",
                    // max_bytes: u64 = 1_000_000
                    "40420f0000000000",
                    // pruned: Vec<PrunedRange>, compact length 0
                    "00",
                    // deletion_receipts: BTreeMap, compact length 0
                    "00",
                    // condemned: bool = false
                    "00",
                    // forks: Vec<Fork>, compact length 1
                    "04",
                    // forks[0].start_seq: u64 = 3
                    "0300000000000000",
                    // forks[0].leaves: compact length 1, then leaf_version = 1,
                    // data_root (0x12 * 32), data_size = 10
                    "04",
                    "01",
                    "1212121212121212121212121212121212121212121212121212121212121212",
                    "0a00000000000000",
                    // forks[0].peaks: compact length 1, then the peak (0x34 * 32)
                    "04",
                    "3434343434343434343434343434343434343434343434343434343434343434",
                    // forks[0].own_from: u64 = 1
                    "0100000000000000",
                ),
            );
        }

        #[test]
        fn pruned_range() {
            assert_golden(
                PrunedRange {
                    first_seq: 2,
                    leaves: Vec::new(),
                    new_start_seq: 2,
                    forks: vec![Fork {
                        start_seq: 1,
                        leaves: vec![MmrLeaf {
                            leaf_version: LEAF_VERSION,
                            data_root: H256::repeat_byte(0x12),
                            data_size: 10,
                        }],
                        peaks: vec![H256::repeat_byte(0x34)],
                        own_from: 0,
                    }],
                },
                concat!(
                    // first_seq: u64 = 2
                    "0200000000000000",
                    // leaves: Vec<MmrLeaf>, compact length 0
                    "00",
                    // new_start_seq: u64 = 2
                    "0200000000000000",
                    // forks: Vec<Fork>, compact length 1
                    "04",
                    // forks[0].start_seq: u64 = 1
                    "0100000000000000",
                    // forks[0].leaves: compact length 1, then leaf_version = 1,
                    // data_root (0x12 * 32), data_size = 10
                    "04",
                    "01",
                    "1212121212121212121212121212121212121212121212121212121212121212",
                    "0a00000000000000",
                    // forks[0].peaks: compact length 1, then the peak (0x34 * 32)
                    "04",
                    "3434343434343434343434343434343434343434343434343434343434343434",
                    // forks[0].own_from: u64 = 0
                    "0000000000000000",
                ),
            );
        }

        #[test]
        fn chunk_tree_node() {
            assert_golden(
                ChunkTreeNode::Chunk(vec![1, 2, 3, 4, 5]),
                concat!(
                    // variant 0 (Chunk)
                    "00",
                    // data: Vec<u8>, compact length 5, then the bytes
                    "14",
                    "0102030405",
                ),
            );
            assert_golden(ChunkTreeNode::Chunk(vec![]), "0000");
            assert_golden(
                ChunkTreeNode::Internal {
                    left: H256::repeat_byte(0x11),
                    right: H256::repeat_byte(0x22),
                },
                concat!(
                    // variant 1 (Internal)
                    "01",
                    // left, right: H256 each, fixed-size, no length prefix
                    "1111111111111111111111111111111111111111111111111111111111111111",
                    "2222222222222222222222222222222222222222222222222222222222222222",
                ),
            );
        }

        #[test]
        fn mmr_leaf() {
            // Also hashed (`hash_leaf(leaf.encode())`) to build the MMR, so a
            // layout change breaks on-chain MMR root reproducibility too.
            assert_golden(
                MmrLeaf {
                    leaf_version: LEAF_VERSION,
                    data_root: H256::repeat_byte(0xcd),
                    data_size: 111,
                },
                concat!(
                    // leaf_version: u8 = 1
                    "01",
                    // data_root: H256 (0xcd * 32)
                    "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd",
                    // data_size: u64 = 111 (little-endian)
                    "6f00000000000000",
                ),
            );
        }

        #[test]
        fn refcount_entry() {
            let golden = concat!(
                // count: u64 = 3 (little-endian)
                "0300000000000000",
                // charged_bucket: u64 = 7
                "0700000000000000",
                // bytes: u64 = 1024
                "0004000000000000",
                // kind: variant 1 (Internal)
                "01",
            );
            assert_golden(
                RefcountEntry {
                    count: 3,
                    charged_bucket: 7,
                    bytes: 1024,
                    kind: NodeKind::Internal,
                },
                golden,
            );
            let bytes = array_bytes::hex2bytes(golden).unwrap();
            assert_eq!(bytes.len(), 25);
            // Truncated, or an unknown kind.
            assert!(RefcountEntry::decode_all(&mut &bytes[..24]).is_err());
            assert!(RefcountEntry::decode_all(&mut &[&bytes[..24], &[9]].concat()[..]).is_err());
        }

        #[test]
        fn decode_all_rejects_trailing_bytes() {
            let mut encoded = BucketState::new(1_000).encode();
            encoded.extend_from_slice(&[0xff, 0xff]);
            assert!(BucketState::decode_all(&mut &encoded[..]).is_err());

            let mut encoded = ChunkTreeNode::Chunk(vec![1, 2, 3]).encode();
            encoded.push(0x00);
            assert!(ChunkTreeNode::decode_all(&mut &encoded[..]).is_err());

            let mut encoded = RefcountEntry {
                count: 1,
                charged_bucket: 1,
                bytes: 64,
                kind: NodeKind::Chunk,
            }
            .encode();
            encoded.push(0x00);
            assert!(RefcountEntry::decode_all(&mut &encoded[..]).is_err());
        }
    }

    #[test]
    fn bucket_state_new_is_empty() {
        let bucket = BucketState::new(1_000);
        assert_eq!(bucket.leaf_count(), 0);
        assert_eq!(bucket.used_bytes, 0);
        assert_eq!(bucket.max_bytes, 1_000);
    }

    #[test]
    fn bucket_state_leaf_count_tracks_leaves() {
        let mut bucket = BucketState::new(1_000);
        bucket.leaves.push(MmrLeaf {
            leaf_version: LEAF_VERSION,
            data_root: H256::repeat_byte(0xcd),
            data_size: 111,
        });
        assert_eq!(bucket.leaf_count(), 1);
    }

    #[test]
    fn from_wire_with_data_only_is_a_chunk() {
        assert_eq!(
            ChunkTreeNode::from_wire(Some(vec![1, 2, 3]), None).unwrap(),
            ChunkTreeNode::Chunk(vec![1, 2, 3])
        );
    }

    #[test]
    fn from_wire_rejects_a_chunk_above_default_chunk_size() {
        let max = DEFAULT_CHUNK_SIZE as usize;
        assert!(ChunkTreeNode::from_wire(Some(vec![7; max]), None).is_ok());
        assert!(matches!(
            ChunkTreeNode::from_wire(Some(vec![7; max + 1]), None),
            Err(Error::ChunkTooLarge { size }) if size == max as u64 + 1
        ));
    }

    #[test]
    fn from_wire_with_children_only_is_an_internal_node() {
        let (left, right) = (H256::repeat_byte(1), H256::repeat_byte(2));
        assert_eq!(
            ChunkTreeNode::from_wire(None, Some(vec![left, right])).unwrap(),
            ChunkTreeNode::Internal { left, right }
        );
    }

    #[test]
    fn from_wire_rejects_wrong_child_count() {
        let child = H256::repeat_byte(1);
        for children in [vec![], vec![child], vec![child, child, child]] {
            let count = children.len();
            let err = ChunkTreeNode::from_wire(None, Some(children)).unwrap_err();
            assert!(matches!(err, Error::InvalidChildCount(n) if n == count));
        }
    }

    #[test]
    fn from_wire_rejects_both_or_neither_of_data_and_children() {
        let (left, right) = (H256::repeat_byte(1), H256::repeat_byte(2));
        assert!(matches!(
            ChunkTreeNode::from_wire(Some(vec![1]), Some(vec![left, right])),
            Err(Error::InvalidNode)
        ));
        assert!(matches!(
            ChunkTreeNode::from_wire(None, None),
            Err(Error::InvalidNode)
        ));
    }

    #[test]
    fn chunk_size_and_hash_come_from_its_data() {
        let node = ChunkTreeNode::Chunk(vec![1, 2, 3]);
        assert_eq!(node.size(), 3);
        assert_eq!(node.hash(), storage_primitives::hash_leaf(&[1, 2, 3]));
    }

    #[test]
    fn internal_size_and_hash_come_from_its_children() {
        let left = H256::repeat_byte(0x11);
        let right = H256::repeat_byte(0x22);
        let node = ChunkTreeNode::Internal { left, right };

        assert_eq!(node.size(), 64);
        assert_eq!(node.hash(), hash_children(left, right));
    }
}
