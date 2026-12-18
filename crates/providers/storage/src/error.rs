// SPDX-License-Identifier: Apache-2.0

//! Error types for the storage engine.

use sp_core::H256;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum Error {
    #[error("Node not found: {0:?}")]
    NodeNotFound(H256),

    #[error("Commitment not reproducible from local leaves: {0}")]
    CommitmentNotReproducible(String),

    /// A commitment cites leaves this store does not hold: they were pruned
    /// below the local `start_seq`, or lie past the local end.
    #[error(
        "Leaves {start_seq}+{leaf_count} not held locally (local {local_start_seq}..{local_end})"
    )]
    LeavesNotHeld {
        start_seq: u64,
        leaf_count: u64,
        local_start_seq: u64,
        local_end: u64,
    },

    #[error("Children missing: {0:?}")]
    ChildrenMissing(Vec<H256>),

    /// An internal node arrived with a child list that is not exactly two
    /// hashes. Send the left and right child hashes.
    #[error("Invalid child count: expected 2, got {0}")]
    InvalidChildCount(usize),

    /// A node arrived with both `data` and `children`, or with neither. Send
    /// `data` for a chunk or `children` for an internal node.
    #[error("A node is either data (a chunk) or children (an internal node)")]
    InvalidNode,

    #[error("Quota exceeded: used {used}, max {max}")]
    QuotaExceeded { used: u64, max: u64 },

    #[error("Invalid start_seq: requested {requested}, valid range {current}..={end}")]
    InvalidStartSeq {
        requested: u64,
        current: u64,
        end: u64,
    },

    /// A leaf chunk above `DEFAULT_CHUNK_SIZE` bytes. Split the data into chunks
    /// of at most that size.
    #[error("Chunk too large: {size} bytes, max {max}", max = storage_primitives::DEFAULT_CHUNK_SIZE)]
    ChunkTooLarge { size: u64 },

    /// A leaf chunk of 0 bytes. Empty data has no chunks.
    #[error("Empty chunk")]
    EmptyChunk,

    /// An internal node that is not the root of a canonical chunk tree: its
    /// left child is not a complete tree over full chunks, or its right child
    /// has more bytes than its left child.
    #[error("Non-canonical node")]
    NonCanonicalNode,

    /// `chunk_index` is at or beyond the chunk count of the tree under the
    /// data root: the leaf has no such chunk.
    #[error("Chunk index {chunk_index} out of range: the tree has {chunk_count} chunks")]
    ChunkIndexOutOfRange { chunk_index: u64, chunk_count: u64 },

    #[error("Bucket not found: {0}")]
    BucketNotFound(u64),

    /// A commit names data roots that are not stored. Upload them with
    /// `PUT /node`, then commit again.
    #[error("Roots not found: {0:?}")]
    RootsNotFound(Vec<H256>),

    /// A commit names a base the provider holds no MMR for: not a prefix of
    /// an MMR of the bucket's current `start_seq`, and not the empty MMR at
    /// the on-chain snapshot's `start_seq`. Read the provider's commitment or
    /// the snapshot and commit on it.
    #[error("Unknown base: the provider holds no MMR for the commit's base")]
    UnknownBase,

    /// The commit's result does not extend the bucket's on-chain snapshot:
    /// another `start_seq`, an MMR that does not have the snapshot's MMR as
    /// a prefix, or fewer leaves than a snapshot the provider stores. Commit
    /// again with the snapshot as the base.
    #[error("Base superseded: the result does not extend the on-chain snapshot")]
    BaseSuperseded,

    /// The provider holds no MMR with this commitment.
    #[error("Unknown commitment: the provider holds no MMR with this commitment")]
    UnknownCommitment,

    /// Another writer held the bucket past the lock timeout. Retry the
    /// request.
    #[error("Bucket {0} is busy")]
    BucketBusy(u64),

    /// A tree walk visited more than `max_nodes` nodes.
    #[error("Content tree exceeds {max_nodes} nodes")]
    TreeTooLarge { max_nodes: u64 },

    #[error("Invalid hash: expected {expected:?}, got {actual:?}")]
    InvalidHash { expected: H256, actual: H256 },

    /// A tree is not a canonical chunk tree.
    #[error("Non-canonical tree: {0}")]
    NonCanonicalTree(String),

    /// A stored record could not be decoded.
    #[error("Serialization error: {0}")]
    Serialization(#[from] codec::Error),

    /// Building the bucket MMR or a proof from it failed.
    #[error("MMR error: {0}")]
    Mmr(#[from] storage_primitives::mmr::Error),

    /// The RocksDB engine itself failed. Carries the engine's error as
    /// `source()` so the cause survives instead of being flattened into a
    /// message.
    #[error("RocksDB error: {0}")]
    RocksDb(#[from] rocksdb::Error),

    /// A column family the engine expects was absent from the open database:
    /// a layout bug or a database written by a different build, not an I/O
    /// fault.
    #[error("Column family not found: {0}")]
    ColumnFamilyMissing(&'static str),

    /// The database on disk was written in a format this build cannot read.
    /// Opening it anyway would decode its records wrongly, so the engine
    /// refuses rather than reporting phantom missing data.
    #[error("Incompatible on-disk format: {0}")]
    IncompatibleFormat(String),

    /// The store records another chain. Connect to that chain, or use another
    /// storage path.
    #[error("Store belongs to chain {expected:?}, not to chain {connected:?}")]
    ChainMismatch {
        /// Genesis hash recorded in the store.
        expected: H256,
        /// Genesis hash the store was opened with.
        connected: H256,
    },
}
