// SPDX-License-Identifier: Apache-2.0

// TypeScript port of the Merkle functions the primitives use, so a client can
// compute and check CIDs itself without trusting the provider.
//
// Mirrors, byte for byte:
//   - `crates/primitives/storage/src/merkle.rs`      → `merkle_root`, `merkle_tree`, `verify_merkle_proof`
//   - `crates/primitives/storage/src/lib.rs`         → `hash_leaf`, `hash_children`, `DEFAULT_CHUNK_SIZE`
//   - `crates/primitives/storage/src/mmr.rs`         → `bag_peaks`, `append`, `verify_mmr_proof`,
//                                                       `LEAF_VERSION`, `MmrLeaf::chunk_count`
//
// `metadataMerkleRoot` has no Rust counterpart; the photos app anchors its
// result on-chain.
//
// Pure functions, no I/O, browser-safe.

import { blake2b256 } from "@polkadot-labs/hdkd-helpers";

import { bytesEq, compareBytes, concatBytes } from "./bytes.js";

/**
 * Mirror of DEFAULT_CHUNK_SIZE in crates/primitives/storage/src/lib.rs: the
 * chunk size of leaf version 1 (see {@link leafChunkSize}).
 */
export const DEFAULT_CHUNK_SIZE = 256 * 1024;

/** Prefix of an internal node preimage; leaves use a different prefix. */
const NODE_PREFIX = 0x01;

/** Prefix of a Merkle leaf preimage; internal nodes use a different prefix. */
const LEAF_PREFIX = 0x00;

/** Prefix of an MMR peak-bagging preimage. */
const PEAK_PREFIX = 0x02;

/** `u64::MAX / 2`: `verify_mmr_proof` rejects every proof for a larger MMR. */
const MAX_MMR_LEAVES = (1n << 63n) - 1n;

/** One drive entry as it contributes to the metadata Merkle tree. */
export interface MerkleEntry {
  /** Absolute path (e.g. `/Beach/photo.jpg`). */
  path: string;
  /** 32-byte content root (zero-filled for directories). */
  dataRoot: Uint8Array;
  /** Original byte size (0 for directories). */
  size: bigint;
}

/** Hash an internal node: `blake2_256(0x01 ++ left[32] ++ right[32])`. */
export function hashChildren(left: Uint8Array, right: Uint8Array): Uint8Array {
  return blake2b256(concatBytes(Uint8Array.of(NODE_PREFIX), left, right));
}

/**
 * Hash a Merkle leaf: `blake2b-256(0x00 ++ data)`.
 * The prefix keeps the bytes of an internal node
 * from hashing to the same value as a leaf.
 */
export function hashLeaf(data: Uint8Array): Uint8Array {
  const preimage = new Uint8Array(1 + data.length);
  preimage[0] = LEAF_PREFIX;
  preimage.set(data, 1);
  return blake2b256(preimage);
}

/**
 * Combine MMR peaks into the MMR root. Peaks fold from right to left with
 * `blake2b-256(0x02 ++ peak ++ rest)`; one peak is the root itself and no
 * peaks give 32 zero bytes.
 */
export function bagPeaks(peaks: Uint8Array[]): Uint8Array {
  if (peaks.length === 0) return new Uint8Array(32);
  return peaks.reduceRight((rest, peak) => blake2b256(concatBytes(Uint8Array.of(PEAK_PREFIX), peak, rest)));
}

/**
 * Port of `storage_primitives::mmr::append`: the peaks, left to right, of the
 * MMR with `leafCount` leaves and peaks `peaks` after `leaf` is appended.
 * `peaks` must have one peak per one bit of `leafCount`; throws if it has
 * fewer.
 */
export function mmrAppend(peaks: Uint8Array[], leafCount: bigint, leaf: MmrLeaf): Uint8Array[] {
  const out = peaks.slice();
  let node = mmrLeafHash(leaf);
  // Each trailing one bit of the leaf count is a peak the new node merges with.
  for (let rest = leafCount; (rest & 1n) === 1n; rest >>= 1n) {
    const left = out.pop();
    if (!left) throw new Error(`${peaks.length} peaks are too few for an MMR of ${leafCount} leaves`);
    node = hashChildren(left, node);
  }
  out.push(node);
  return out;
}

/**
 * Merkle root over `leaves`; an odd last node of a level moves up unchanged.
 * Empty → 32 zero bytes; a single leaf → a copy of that leaf.
 */
export function merkleRoot(leaves: Uint8Array[]): Uint8Array {
  return merkleTree(leaves).root;
}

/** Internal node of a Merkle tree: `hash = hashChildren(left, right)`. */
export interface MerkleNode {
  hash: Uint8Array;
  left: Uint8Array;
  right: Uint8Array;
}

/**
 * Root and internal nodes of the Merkle tree over `leaves`, mirroring
 * `storage_primitives::merkle_tree`. `nodes` is bottom-up, level by level,
 * left to right; a provider stores each one with data `left ++ right` and
 * children `[left, right]`. No leaves → zero root; one leaf → a copy of that
 * leaf, no nodes. Equal subtrees appear once per position, so a hash can repeat.
 */
export function merkleTree(leaves: Uint8Array[]): { root: Uint8Array; nodes: MerkleNode[] } {
  if (leaves.length === 0) return { root: new Uint8Array(32), nodes: [] };
  // Copy so the returned root never aliases the caller's input leaf buffer.
  if (leaves.length === 1) return { root: leaves[0].slice(), nodes: [] };

  let level = leaves.slice();
  const nodes: MerkleNode[] = [];
  while (level.length > 1) {
    const next: Uint8Array[] = [];
    for (let i = 0; i < level.length; i += 2) {
      // An odd last node moves up unchanged.
      if (i + 1 === level.length) {
        next.push(level[i]);
        continue;
      }
      const hash = hashChildren(level[i], level[i + 1]);
      nodes.push({ hash, left: level[i], right: level[i + 1] });
      next.push(hash);
    }
    level = next;
  }
  return { root: level[0], nodes };
}

/**
 * Split bytes into `DEFAULT_CHUNK_SIZE` chunks. Empty input has no chunks.
 * The chunks are views into `bytes`.
 */
export function splitChunks(bytes: Uint8Array): Uint8Array[] {
  const chunks: Uint8Array[] = [];
  for (let off = 0; off < bytes.length; off += DEFAULT_CHUNK_SIZE) {
    chunks.push(bytes.subarray(off, Math.min(off + DEFAULT_CHUNK_SIZE, bytes.length)));
  }
  return chunks;
}

/** Mirror of `LEAF_VERSION` in `crates/primitives/storage/src/mmr.rs`. */
export const LEAF_VERSION = 1;

/**
 * Chunk size of MMR leaf version `version`, or undefined for an unknown
 * version. Mirrors `MmrLeaf::chunk_size`.
 */
export function leafChunkSize(version: number): number | undefined {
  switch (version) {
    case 1:
      return DEFAULT_CHUNK_SIZE;
    default:
      return undefined;
  }
}

/**
 * Number of chunks under a committed MMR leaf: every chunk has the chunk size
 * of the leaf's `leaf_version` except the last, which has 1 to chunk size
 * bytes. Empty data has no chunks. Mirrors `MmrLeaf::chunk_count`. Throws for
 * an unknown version.
 */
export function leafChunkCount(leaf: { leaf_version: number; data_size: number | bigint }): number {
  const chunkSize = leafChunkSize(leaf.leaf_version);
  if (chunkSize === undefined) {
    throw new Error(`unknown MMR leaf version ${leaf.leaf_version}`);
  }
  return chunkCount(leaf.data_size, chunkSize);
}

/**
 * Number of chunks (tree leaves) of data with `dataSize` bytes, at
 * `chunkSize` bytes per chunk; empty data has none.
 */
export function chunkCount(dataSize: bigint | number, chunkSize: number = DEFAULT_CHUNK_SIZE): number {
  const size = BigInt(dataSize);
  const step = BigInt(chunkSize);
  return Number((size + step - 1n) / step);
}

/**
 * A blob's `data_root`, which is also its CID: chunk the bytes at
 * `DEFAULT_CHUNK_SIZE`, leaf-hash each chunk, then `merkleRoot` over the chunk
 * hashes. A single chunk yields its own hash. Empty data has no chunk tree, so
 * it throws. Mirrors `StorageUserClient::upload` with the default chunking.
 */
export function computeDataRoot(bytes: Uint8Array): Uint8Array {
  if (bytes.length === 0) throw new Error("empty data has no chunk tree");
  return merkleRoot(splitChunks(bytes).map(hashLeaf));
}

/**
 * Check a chunk proof from `GET /read` (the siblings of
 * `storage_primitives::build_merkle_proofs`) against `dataRoot`, like
 * `storage_primitives::verify_merkle_proof`. The path bits come from `index`.
 * `chunks` is the blob's chunk count; it fixes the expected sibling count, so
 * a proof for a different tree shape fails.
 */
export function verifyChunkProof(
  chunkHash: Uint8Array,
  index: number,
  siblings: Uint8Array[],
  dataRoot: Uint8Array,
  chunks: number,
): boolean {
  if (index < 0 || index >= chunks) return false;
  let current = chunkHash;
  let idx = index;
  let width = chunks;
  let used = 0;
  while (width > 1) {
    // An odd last node moves up without a sibling.
    if (idx !== width - 1 || width % 2 === 0) {
      if (used === siblings.length) return false;
      const sibling = siblings[used++];
      current = idx % 2 === 1 ? hashChildren(sibling, current) : hashChildren(current, sibling);
    }
    idx = Math.floor(idx / 2);
    width = Math.ceil(width / 2);
  }
  return used === siblings.length && bytesEq(current, dataRoot);
}

/** `MmrLeaf` of `storage_primitives`. */
export interface MmrLeaf {
  /** Leaf format version, see {@link LEAF_VERSION}. */
  leafVersion: number;
  dataRoot: Uint8Array;
  dataSize: bigint;
}

/** `MmrProof` of `storage_primitives`. */
export interface MmrProof {
  leaf: MmrLeaf;
  /**
   * The peaks left of the leaf's peak (left to right), the siblings from the
   * leaf up to its peak, then one hash of the bagged peaks to its right.
   */
  items: Uint8Array[];
}

/** Largest `leaf_count` a `Commitment` decodes with (`storage_primitives::MAX_LEAF_COUNT`). */
export const MAX_LEAF_COUNT = 1n << 48n;

/** `storage_primitives::MmrConsistencyProof`. */
export interface MmrConsistencyProof {
  /** Peaks of the earlier MMR, highest first. */
  prevPeaks: Uint8Array[];
  /**
   * The right siblings that grow the lowest earlier peak into the new peak
   * that contains the earlier MMR's last leaf, lowest level first, then one
   * hash of the bagged new peaks right of that peak, if any.
   */
  items: Uint8Array[];
}

/** The `(mmr_root, start_seq, leaf_count)` of an MMR. */
export interface MmrCommitment {
  mmrRoot: Uint8Array;
  startSeq: bigint;
  leafCount: bigint;
}

function popcount(value: bigint): number {
  let count = 0;
  for (let rest = value; rest > 0n; rest >>= 1n) count += Number(rest & 1n);
  return count;
}

/**
 * Port of `storage_primitives::verify_consistency_proof`: `proof` shows that
 * the MMR of `prev` is a prefix of the MMR of `next`. Requires the same
 * `startSeq`, `0 < prev.leafCount < next.leafCount <= MAX_LEAF_COUNT`, and
 * exactly the items the two leaf counts call for.
 */
export function verifyConsistencyProof(proof: MmrConsistencyProof, prev: MmrCommitment, next: MmrCommitment): boolean {
  const m = prev.leafCount;
  const n = next.leafCount;
  if (prev.startSeq !== next.startSeq || m === 0n || m >= n || n > MAX_LEAF_COUNT) return false;
  if ([...proof.prevPeaks, ...proof.items].some((hash) => hash.length !== 32)) return false;
  if (proof.prevPeaks.length !== popcount(m) || !bytesEq(bagPeaks(proof.prevPeaks), prev.mmrRoot)) return false;
  // Height of the new peak that contains leaf `m - 1`. The earlier peaks
  // above it are also the new peaks left of it.
  const height = ((m - 1n) ^ n).toString(2).length - 1;
  const left = popcount(m >> BigInt(height + 1));
  const lower = proof.prevPeaks.slice(left).reverse();
  let nextLower = 0;
  let nextItem = 0;

  // Grow the lowest earlier peak up to `height`. A set bit of `m - 1` puts
  // the sibling on the left: the earlier peak of that height. A clear bit
  // puts it on the right: the next item.
  let node = lower[nextLower++];
  if (!node) return false;
  const lowest = (m & -m).toString(2).length - 1;
  for (let level = lowest; level < height; level++) {
    if (((m - 1n) >> BigInt(level)) & 1n) {
      const sibling = lower[nextLower++];
      if (!sibling) return false;
      node = hashChildren(sibling, node);
    } else {
      const sibling = proof.items[nextItem++];
      if (!sibling) return false;
      node = hashChildren(node, sibling);
    }
  }
  if (nextLower !== lower.length) return false;

  const newPeaks = [...proof.prevPeaks.slice(0, left), node];
  // One item bags the new peaks right of the grown peak.
  if ((n & ((1n << BigInt(height)) - 1n)) !== 0n) {
    const right = proof.items[nextItem++];
    if (!right) return false;
    newPeaks.push(right);
  }
  return nextItem === proof.items.length && bytesEq(bagPeaks(newPeaks), next.mmrRoot);
}

/**
 * Port of `storage_primitives::verify_mmr_proof`: the proof is for leaf
 * `leafIndex` of an MMR with `leafCount` leaves, has the item count that
 * shape requires, and the leaf hashes up to `mmrRoot`. A proof for another
 * leaf of the same MMR fails, and so does every proof for more than
 * `u64::MAX / 2` leaves.
 */
export function verifyMmrProof(proof: MmrProof, leafIndex: bigint, mmrRoot: Uint8Array, leafCount: bigint): boolean {
  if (leafIndex < 0n || leafIndex >= leafCount || leafCount > MAX_MMR_LEAVES) return false;

  // The leaf's peak, its index within that peak's subtree, and the subtree height.
  let remaining = leafCount;
  let offset = 0n;
  let peakIndex = 0;
  let height = 0;
  for (;;) {
    height = remaining.toString(2).length - 1;
    const subtreeLeaves = 1n << BigInt(height);
    if (leafIndex < offset + subtreeLeaves) break;
    offset += subtreeLeaves;
    remaining -= subtreeLeaves;
    peakIndex++;
  }
  const localIndex = leafIndex - offset;
  const hasRightPeaks = remaining > 1n << BigInt(height);
  if (proof.items.length !== peakIndex + height + (hasRightPeaks ? 1 : 0)) return false;

  let current = mmrLeafHash(proof.leaf);
  for (let k = 0; k < height; k++) {
    const sibling = proof.items[peakIndex + k];
    const isRight = ((localIndex >> BigInt(k)) & 1n) === 1n;
    current = isRight ? hashChildren(sibling, current) : hashChildren(current, sibling);
  }
  // The bagged right peaks count as one peak: bagging folds from the right.
  const peaks = [...proof.items.slice(0, peakIndex), current, ...proof.items.slice(peakIndex + height)];
  return bytesEq(bagPeaks(peaks), mmrRoot);
}

/**
 * Hash of an MMR leaf: the leaf hash of `leaf_version ++ data_root ++
 * u64_le(data_size)`, as `MmrLeaf::hash` in
 * crates/primitives/storage.
 */
export function mmrLeafHash(leaf: MmrLeaf): Uint8Array {
  return hashLeaf(
    concatBytes(new Uint8Array([leaf.leafVersion]), leaf.dataRoot, u64le(leaf.dataSize)),
  );
}

/**
 * The drive's metadata Merkle root: one leaf per entry over
 * `utf8(path) ++ data_root[32] ++ u64_le(size)`, entries ordered by UTF-8 byte
 * value, folded by `merkleRoot`.
 * Empty drive → 32 zero bytes.
 */
export function metadataMerkleRoot(entries: MerkleEntry[]): Uint8Array {
  const encoder = new TextEncoder();
  const prepared = entries
    .map((e) => ({ pathBytes: encoder.encode(e.path), dataRoot: e.dataRoot, size: e.size }))
    .sort((a, b) => compareBytes(a.pathBytes, b.pathBytes));

  const leaves = prepared.map((e) => hashLeaf(concatBytes(e.pathBytes, e.dataRoot, u64le(e.size))));
  return merkleRoot(leaves);
}

/** Encode a `u64` as 8 little-endian bytes (`codec::Encode` for a plain `u64`). */
export function u64le(value: bigint): Uint8Array {
  const out = new Uint8Array(8);
  new DataView(out.buffer).setBigUint64(0, value, true);
  return out;
}

