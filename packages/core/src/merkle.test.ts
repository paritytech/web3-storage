// SPDX-License-Identifier: Apache-2.0

import { existsSync, readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { blake2b256 } from "@polkadot-labs/hdkd-helpers";
import {
  bagPeaks,
  mmrAppend,
  computeDataRoot,
  DEFAULT_CHUNK_SIZE,
  hashChildren,
  hashLeaf,
  LEAF_VERSION,
  leafChunkCount,
  merkleRoot,
  metadataMerkleRoot,
  merkleTree,
  mmrLeafHash,
  splitChunks,
  u64le,
  verifyChunkProof,
  verifyConsistencyProof,
  verifyMmrProof,
  type MerkleEntry,
} from "./merkle.js";
import { computeCid } from "./verify.js";
import { concatBytes, hexToBytes, toHex } from "./bytes.js";

const ZERO32 = new Uint8Array(32);

// Expected values come from an independent blake2b-256 computation over the
// documented preimages; the Rust tests in crates/primitives/storage assert the
// same leaf, node and root values.
describe("golden vectors", () => {
  const enc = new TextEncoder();
  const leafA = hashLeaf(enc.encode("a"));
  const leafB = hashLeaf(enc.encode("b"));
  const leafC = hashLeaf(enc.encode("c"));

  it("hashes a leaf with the 0x00 prefix", () => {
    expect(toHex(hashLeaf(new Uint8Array(0)))).toBe(
      "0x03170a2e7597b7b7e3d84c05391d139a62b157e78786d8c082f29dcf4c111314",
    );
    expect(toHex(hashLeaf(enc.encode("abc")))).toBe(
      "0x4b44b5a5f9e6fafead231e4d609a8e88053a6053c087b68e24e31faf0fb8dfe7",
    );
    expect(toHex(computeCid(enc.encode("abc")))).toBe(toHex(hashLeaf(enc.encode("abc"))));
    expect(toHex(hashLeaf(enc.encode("abc")))).not.toBe(toHex(blake2b256(enc.encode("abc"))));
    expect(toHex(leafA)).toBe("0x7234082e1dd0b5ec0acd71875d61c9f374af30c100bc4de7aa4eb3f15bbed686");
    expect(toHex(leafB)).toBe("0xb3d5dedf654e9fc853bdc5daf79330c5a1eaf2b910f2a36c72ef8ea999ccf953");
    expect(toHex(leafC)).toBe("0x960259f5c0885e7b7967cc25158bc9069db1ca8222e7beffdfffe5dea0297966");
  });

  it("hashes an internal node with the 0x01 prefix", () => {
    expect(toHex(hashChildren(leafA, leafB))).toBe(
      "0xee616625a590167bc4b3dc703ab4f3f2ddecbee6b9d05fee9281f02046e6082e",
    );
  });

  it("moves the odd leaf of a 3-chunk root up a level", () => {
    expect(toHex(merkleRoot([leafA, leafB, leafC]))).toBe(
      "0x17321db51c1ef3ec1f77e271aa300b4e5c6091708bcba37e46025774a26142ee",
    );
  });

  it("hashes an MMR leaf over leaf_version, data_root and data_size", () => {
    const leaf = { leafVersion: LEAF_VERSION, dataRoot: new Uint8Array(32).fill(0x11), dataSize: 1n };
    expect(toHex(mmrLeafHash(leaf))).toBe("0x3a6da5f01fed323d1107f30c59b90bfb7c8a14a83a6a2db452b88cb1ecd21f5e");
  });

  it("tags metadata leaves and nodes", () => {
    const entries: MerkleEntry[] = [
      { path: "/a.jpg", dataRoot: leafA, size: 1n },
      { path: "/b.jpg", dataRoot: leafB, size: 2n },
    ];
    expect(toHex(metadataMerkleRoot(entries))).toBe(
      "0xa179f8563e699338a92ca5e7836273a048160ed61ce8bd4eb9af12b5b275da94",
    );
  });

  it("does not let node bytes verify as a leaf", () => {
    const nodeBytes = concatBytes(leafA, leafB);
    expect(toHex(hashLeaf(nodeBytes))).not.toBe(toHex(hashChildren(leafA, leafB)));
  });

  it("bags MMR peaks right to left with the 0x02 prefix", () => {
    const peaks = [1, 2, 3].map((b) => new Uint8Array(32).fill(b));
    expect(toHex(bagPeaks(peaks.slice(0, 2)))).toBe(
      "0x39ffd1718a7a2d0f61de8f7902cb47d9661392d004d5b91e835ccd3d475cd035",
    );
    expect(toHex(bagPeaks(peaks))).toBe(
      "0xde6b5def5927714c7e957d45b39ba6b3cb1b24c08d3d72e038387f46268eb23f",
    );
  });

  it("returns one peak as the root and zero for no peaks", () => {
    const peak = new Uint8Array(32).fill(7);
    expect(bagPeaks([peak])).toEqual(peak);
    expect(bagPeaks([])).toEqual(ZERO32);
  });
});

describe("merkleRoot", () => {
  it("empty → 32 zero bytes", () => {
    expect(toHex(merkleRoot([]))).toBe(toHex(ZERO32));
  });

  it("single leaf → that leaf verbatim", () => {
    const leaf = computeCid(new TextEncoder().encode("leaf"));
    expect(toHex(merkleRoot([leaf]))).toBe(toHex(leaf));
  });

  it("two leaves → hash of the pair; matches hashChildren", () => {
    const a = computeCid(new TextEncoder().encode("a"));
    const b = computeCid(new TextEncoder().encode("b"));
    expect(toHex(merkleRoot([a, b]))).toBe(toHex(hashChildren(a, b)));
  });

  it("three leaves move the odd leaf up a level", () => {
    const a = computeCid(new TextEncoder().encode("a"));
    const b = computeCid(new TextEncoder().encode("b"));
    const c = computeCid(new TextEncoder().encode("c"));
    const expected = hashChildren(hashChildren(a, b), c);
    expect(toHex(merkleRoot([a, b, c]))).toBe(toHex(expected));
  });

  // Roots over blake2b256([i]) for i in 1..=n, from the same independent
  // computation as the Rust golden vectors in crates/primitives/storage/src/merkle.rs.
  it("matches the Rust golden roots for 1 to 9 leaves", () => {
    const golden = [
      "ee155ace9c40292074cb6aff8c9ccdd273c81648ff1149ef36bcea6ebb8a3e25",
      "5632fced358a72ed6fd53ada497c9980a010c7e82c8386a10c12f2f27f9195f3",
      "56d7f37e08c1fac178a24ff1a5cc3413e35e4816ad2ce2a79120f3072bc9c618",
      "226e43e73fc2eb5cb50dc8f74106275685bf54f1aabd6e07e67c285f6f1032f9",
      "96c211dab54f3b6abd7a0f240df556dc810fc28d216c3b60dde7f491bbb5805e",
      "ea39f530b256e22bbff141464469eca0da922437cbab3e08fc706ac147ddc002",
      "470b3383b4658c30ba2466cc75dba6f0316fbe66e0e711708b47a85650f803b1",
      "734ed4bd23af21a41d23be13e369e592f49499fd2ef89e1b33b96a4540daa0f7",
      "c487902011078c0f151b8986afe18f487d7c69f46d58fd4ce293ade5b2a40ce5",
    ];
    golden.forEach((expected, i) => {
      const leaves = Array.from({ length: i + 1 }, (_, j) => blake2b256(Uint8Array.of(j + 1)));
      expect(toHex(merkleRoot(leaves)).replace(/^0x/, "")).toBe(expected);
    });
  });
});

describe("leafChunkCount", () => {
  it("rounds up with the chunk size of the leaf version and is zero for empty data", () => {
    const chunk = DEFAULT_CHUNK_SIZE;
    const count = (data_size: number | bigint) =>
      leafChunkCount({ leaf_version: LEAF_VERSION, data_size });
    expect(count(0)).toBe(0);
    expect(count(1)).toBe(1);
    expect(count(chunk)).toBe(1);
    expect(count(BigInt(chunk + 1))).toBe(2);
    expect(count(2 * chunk + 10)).toBe(3);
  });

  it("counts a u64::MAX data size exactly", () => {
    const max = (1n << 64n) - 1n;
    const chunk = BigInt(DEFAULT_CHUNK_SIZE);
    expect(leafChunkCount({ leaf_version: LEAF_VERSION, data_size: max })).toBe(
      Number((max + chunk - 1n) / chunk),
    );
  });

  it("throws for an unknown leaf version", () => {
    expect(() => leafChunkCount({ leaf_version: LEAF_VERSION + 1, data_size: 1 })).toThrow(
      "unknown MMR leaf version",
    );
  });
});

describe("computeDataRoot", () => {
  it("empty data has no chunk tree", () => {
    expect(() => computeDataRoot(new Uint8Array(0))).toThrow("empty data has no chunk tree");
  });

  it("single sub-chunk file → its own chunk hash", () => {
    const bytes = new TextEncoder().encode("hello world");
    expect(toHex(computeDataRoot(bytes))).toBe(toHex(hashLeaf(bytes)));
  });

  it("multi-chunk file folds chunk hashes via the Merkle tree", () => {
    const chunk = DEFAULT_CHUNK_SIZE;
    const bytes = new Uint8Array(chunk + 100).fill(7);
    const h0 = hashLeaf(bytes.subarray(0, chunk));
    const h1 = hashLeaf(bytes.subarray(chunk));
    expect(toHex(computeDataRoot(bytes))).toBe(toHex(hashChildren(h0, h1)));
  });
});

describe("merkleTree", () => {
  const leaf = (n: number) => computeCid(new Uint8Array([n]));

  it("returns no nodes for zero or one leaf", () => {
    expect(merkleTree([]).nodes).toEqual([]);
    expect(merkleTree([leaf(1)])).toEqual({ root: leaf(1), nodes: [] });
  });

  it("returns the internal nodes bottom-up; an odd leaf moves up without a node", () => {
    const [a, b, c] = [leaf(1), leaf(2), leaf(3)];
    const ab = hashChildren(a, b);
    const { root, nodes } = merkleTree([a, b, c]);
    expect(nodes).toEqual([
      { hash: ab, left: a, right: b },
      { hash: root, left: ab, right: c },
    ]);
    expect(toHex(root)).toBe(toHex(merkleRoot([a, b, c])));
  });

  it("n leaves have n - 1 internal nodes, the root last", () => {
    for (let n = 2; n <= 9; n++) {
      const leaves = Array.from({ length: n }, (_, i) => leaf(i + 1));
      const { root, nodes } = merkleTree(leaves);
      expect(nodes).toHaveLength(n - 1);
      expect(toHex(nodes[nodes.length - 1].hash)).toBe(toHex(root));
    }
  });
});

describe("splitChunks", () => {
  it("splits at 256 KiB; empty input has no chunks", () => {
    expect(splitChunks(new Uint8Array(0))).toEqual([]);
    expect(splitChunks(new Uint8Array(256 * 1024 * 2 + 1)).map((c) => c.length)).toEqual([262144, 262144, 1]);
  });
});

describe("verifyChunkProof", () => {
  const leaves = [1, 2, 3].map((n) => computeCid(new Uint8Array([n])));
  const root = merkleRoot(leaves);
  const ab = hashChildren(leaves[0], leaves[1]);

  it("accepts proofs for every leaf and rejects a wrong index, count or length", () => {
    expect(verifyChunkProof(leaves[0], 0, [leaves[1], leaves[2]], root, 3)).toBe(true);
    expect(verifyChunkProof(leaves[1], 1, [leaves[0], leaves[2]], root, 3)).toBe(true);
    // The odd last leaf has no sibling at the bottom level.
    expect(verifyChunkProof(leaves[2], 2, [ab], root, 3)).toBe(true);
    expect(verifyChunkProof(leaves[2], 3, [ab], root, 3)).toBe(false);
    expect(verifyChunkProof(leaves[2], 2, [ab], root, 4)).toBe(false);
    expect(verifyChunkProof(leaves[2], 2, [ab, ab], root, 3)).toBe(false);
    expect(verifyChunkProof(leaves[0], 0, [], leaves[0], 1)).toBe(true);
  });
});

describe("verifyMmrProof", () => {
  const leafHash = (l: { leafVersion: number; dataRoot: Uint8Array; dataSize: bigint }) =>
    hashLeaf(concatBytes(new Uint8Array([l.leafVersion]), l.dataRoot, u64le(l.dataSize)));
  const leaves = [1, 2, 3].map((n) => ({
    leafVersion: LEAF_VERSION,
    dataRoot: computeCid(new Uint8Array([n])),
    dataSize: 1n,
  }));
  const hashes = leaves.map(leafHash);
  const peak0 = hashChildren(hashes[0], hashes[1]);
  const mmrRoot = bagPeaks([peak0, hashes[2]]);
  // Items: left peaks, siblings up to the leaf's peak, the bagged right peaks.
  const proof1 = { leaf: leaves[1], items: [hashes[0], hashes[2]] };
  const proof2 = { leaf: leaves[2], items: [peak0] };

  it("mmrAppend builds the peaks leaf by leaf", () => {
    let peaks: Uint8Array[] = [];
    leaves.forEach((leaf, i) => {
      peaks = mmrAppend(peaks, BigInt(i), leaf);
    });
    expect(peaks).toEqual([peak0, hashes[2]]);
    // Leaf 3 merges with both peaks into one.
    const fourth = { leafVersion: LEAF_VERSION, dataRoot: computeCid(new Uint8Array([4])), dataSize: 1n };
    expect(mmrAppend(peaks, 3n, fourth)).toEqual([hashChildren(peak0, hashChildren(hashes[2], leafHash(fourth)))]);
    expect(() => mmrAppend([], 1n, fourth)).toThrow(/too few/);
  });

  it("accepts a leaf under the first and the last peak", () => {
    expect(verifyMmrProof(proof1, 1n, mmrRoot, 3n)).toBe(true);
    expect(verifyMmrProof(proof2, 2n, mmrRoot, 3n)).toBe(true);
  });

  it("bags the peaks right of the leaf's peak into one item", () => {
    // 7 leaves: peaks of 4, 2 and 1 leaves. Leaf 0 has one item for the two right peaks.
    const more = [4, 5, 6, 7].map((n) => leafHash({ leafVersion: LEAF_VERSION, dataRoot: computeCid(new Uint8Array([n])), dataSize: 1n }));
    const all = [...hashes, ...more];
    const p4 = hashChildren(hashChildren(all[0], all[1]), hashChildren(all[2], all[3]));
    const p2 = hashChildren(all[4], all[5]);
    const root7 = bagPeaks([p4, p2, all[6]]);
    const items = [all[1], hashChildren(all[2], all[3]), bagPeaks([p2, all[6]])];
    expect(verifyMmrProof({ leaf: leaves[0], items }, 0n, root7, 7n)).toBe(true);
    // The same right peaks as two items fail.
    expect(verifyMmrProof({ leaf: leaves[0], items: [...items.slice(0, 2), p2, all[6]] }, 0n, root7, 7n)).toBe(false);
  });

  it("rejects a proof for another leaf index", () => {
    expect(verifyMmrProof(proof1, 0n, mmrRoot, 3n)).toBe(false);
    expect(verifyMmrProof(proof2, 3n, mmrRoot, 3n)).toBe(false);
    // A proof for an older leaf fails as the last leaf.
    expect(verifyMmrProof(proof1, 2n, mmrRoot, 3n)).toBe(false);
  });

  // Written by `crates/primitives/storage/src/mmr.rs` (`proof_vectors`): run
  // `just mmr-proof-vectors`, and again after `mmr.rs` changes. Skipped
  // locally if missing; required in CI.
  const vectorsUrl = new URL("../../../.test-vectors/mmr-proofs.json", import.meta.url);
  const vectorsMissing = !process.env.CI && !existsSync(vectorsUrl);
  it.skipIf(vectorsMissing)("accepts every proof from Rust, only at its own leaf index", () => {
    expect(existsSync(vectorsUrl), "MMR proof vectors missing; run `just mmr-proof-vectors`").toBe(true);
    const fixture = JSON.parse(readFileSync(vectorsUrl, "utf8")) as {
      vectors: { leaf_count: number; leaf_index: number; root: string; items: string[] }[];
    };
    expect(fixture.vectors).toHaveLength(24);
    for (const v of fixture.vectors) {
      const index = BigInt(v.leaf_index);
      const count = BigInt(v.leaf_count);
      const proof = {
        leaf: {
          leafVersion: LEAF_VERSION,
          dataRoot: new Uint8Array(32).fill(v.leaf_index + 1),
          dataSize: index,
        },
        items: v.items.map(hexToBytes),
      };
      const root = hexToBytes(v.root);
      expect(verifyMmrProof(proof, index, root, count), JSON.stringify(v)).toBe(true);
      if (count > 1n) expect(verifyMmrProof(proof, (index + 1n) % count, root, count)).toBe(false);
    }
  });

  it.skipIf(vectorsMissing)("accepts every consistency proof from Rust, only for its own commitments", () => {
    expect(existsSync(vectorsUrl), "MMR proof vectors missing; run `just mmr-proof-vectors`").toBe(true);
    const fixture = JSON.parse(readFileSync(vectorsUrl, "utf8")) as {
      consistency_vectors: {
        prev_leaf_count: number;
        leaf_count: number;
        prev_root: string;
        root: string;
        prev_peaks: string[];
        items: string[];
      }[];
    };
    expect(fixture.consistency_vectors).toHaveLength(36);
    for (const v of fixture.consistency_vectors) {
      const prev = { mmrRoot: hexToBytes(v.prev_root), startSeq: 5n, leafCount: BigInt(v.prev_leaf_count) };
      const next = { mmrRoot: hexToBytes(v.root), startSeq: 5n, leafCount: BigInt(v.leaf_count) };
      const proof = { prevPeaks: v.prev_peaks.map(hexToBytes), items: v.items.map(hexToBytes) };
      expect(verifyConsistencyProof(proof, prev, next), JSON.stringify(v)).toBe(true);
      expect(verifyConsistencyProof(proof, { ...prev, startSeq: 6n }, next)).toBe(false);
      expect(verifyConsistencyProof(proof, prev, { ...next, mmrRoot: ZERO32 })).toBe(false);
      expect(verifyConsistencyProof({ ...proof, items: [...proof.items, ZERO32] }, prev, next)).toBe(false);
      const short = { ...proof, prevPeaks: [proof.prevPeaks[0].slice(1), ...proof.prevPeaks.slice(1)] };
      expect(verifyConsistencyProof(short, prev, next)).toBe(false);
      if (proof.items.length > 0) {
        expect(verifyConsistencyProof({ ...proof, items: proof.items.slice(1) }, prev, next)).toBe(false);
        const changed = [...proof.items];
        changed[0] = new Uint8Array(32).fill(0xee);
        expect(verifyConsistencyProof({ ...proof, items: changed }, prev, next)).toBe(false);
      }
    }
  });

  it("rejects a changed leaf or root", () => {
    const changed = { ...leaves[2], dataSize: 2n };
    expect(verifyMmrProof({ ...proof2, leaf: changed }, 2n, mmrRoot, 3n)).toBe(false);
    expect(verifyMmrProof(proof2, 2n, ZERO32, 3n)).toBe(false);
  });
});

describe("metadataMerkleRoot", () => {
  it("empty drive → 32 zero bytes", () => {
    expect(toHex(metadataMerkleRoot([]))).toBe(toHex(ZERO32));
  });

  it("orders entries by UTF-8 path bytes regardless of input order", () => {
    const enc = new TextEncoder();
    const leafFor = (e: MerkleEntry) =>
      hashLeaf(concatBytes(enc.encode(e.path), e.dataRoot, u64le(e.size)));
    const a: MerkleEntry = { path: "/a.jpg", dataRoot: ZERO32, size: 1n };
    const b: MerkleEntry = { path: "/b.jpg", dataRoot: ZERO32, size: 2n };
    const expected = toHex(merkleRoot([leafFor(a), leafFor(b)]));
    expect(toHex(metadataMerkleRoot([a, b]))).toBe(expected);
    expect(toHex(metadataMerkleRoot([b, a]))).toBe(expected);
  });
});

describe("u64le", () => {
  it("encodes little-endian", () => {
    expect(toHex(u64le(1n))).toBe("0x0100000000000000");
    expect(toHex(u64le(256n))).toBe("0x0001000000000000");
  });
});
