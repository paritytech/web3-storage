// SPDX-License-Identifier: Apache-2.0

/**
 * In-memory provider node for unit tests. Implements the Layer 0 routes the
 * blob helpers and the file-system tree use (`PUT/GET /node`, `POST
 * /commit`, `GET /read`, `GET /commitment`, `GET /mmr_peaks`, `GET
 * /mmr_proof`) with the same checks and JSON shapes as
 * `crates/providers/http/src/api.rs`. Request signatures are not verified; a
 * write and a Reader-gated read (`GET /commitment`, `GET /mmr_peaks`, `GET
 * /mmr_proof`) only need an `Authorization` header, as on a private bucket.
 * The provider signs commitments with {@link FakeProvider.keypair} under
 * {@link FakeProvider.agreement}. It accepts a prefix of its MMR as a commit
 * base and keeps only the MMR of the latest commit, so a commit on a prefix
 * removes the leaves after it.
 * Exported for tests as `@web3-storage/storage/testing`, not from the package
 * root.
 */

import {
  bagPeaks,
  bytesToBase64,
  DEFAULT_CHUNK_SIZE,
  hashChildren,
  hashLeaf,
  hexToBytes,
  LEAF_VERSION,
  mmrLeafHash,
  nodeHash,
  parseNode,
  toHex,
} from "@web3-storage/core";

import { commitmentPayload, type ProviderAgreement } from "./provider-http.js";
import { toSs58 } from "./address.js";
import { seedToKeypair, type Keypair } from "./signers.js";

/** The provider's default read limits (`ReadLimits` in `crates/providers/http/src/lib.rs`). */
const MAX_READ_BYTES = 4 * 1024 * 1024;
const MAX_READ_CHUNKS = 1024;

interface StoredNode {
  data: Uint8Array;
  children: string[] | null;
}

interface Leaf {
  dataRoot: string;
  dataSize: bigint;
}

export interface FakeCall {
  method: string;
  path: string;
  query: Record<string, string>;
  body?: any;
}

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
}

function leafHash(leaf: Leaf): Uint8Array {
  return mmrLeafHash({
    leafVersion: LEAF_VERSION,
    dataRoot: hexToBytes(leaf.dataRoot),
    dataSize: leaf.dataSize,
  });
}

/** Levels of the Merkle tree over `leaves`, bottom-up; an odd last node moves up unchanged. */
function levels(leaves: Uint8Array[]): Uint8Array[][] {
  const out = [leaves];
  while (out[out.length - 1].length > 1) {
    const prev = out[out.length - 1];
    const next: Uint8Array[] = [];
    for (let i = 0; i < prev.length; i += 2) {
      next.push(i + 1 < prev.length ? hashChildren(prev[i], prev[i + 1]) : prev[i]);
    }
    out.push(next);
  }
  return out;
}

/** MMR over `hashes` as in `crates/primitives/storage/src/mmr.rs`: peaks of perfect subtrees, largest first. */
function mmrPeaks(hashes: Uint8Array[]): { start: number; size: number; levels: Uint8Array[][] }[] {
  const out = [];
  let start = 0;
  let remaining = hashes.length;
  while (remaining > 0) {
    let size = 1;
    while (size * 2 <= remaining) size *= 2;
    out.push({ start, size, levels: levels(hashes.slice(start, start + size)) });
    start += size;
    remaining -= size;
  }
  return out;
}

export class FakeProvider {
  readonly nodes = new Map<string, StoredNode>();
  readonly buckets = new Map<string, Leaf[]>();
  readonly calls: FakeCall[] = [];
  private readonly endedAgreements = new Set<string>();
  /** Signs the commitments. Replace it to return signatures that do not verify with {@link agreement}. */
  keypair: Keypair = seedToKeypair("//Bob");
  /** The account the provider reports in `GET /info`. */
  readonly account = toSs58(this.keypair.publicKey);
  /** This provider's agreement, the same on every bucket. It has no chain: its `checkCommit` accepts every commit. */
  readonly agreement: ProviderAgreement = {
    agreementId: 0,
    genesisHash: new Uint8Array(32),
    providerPublicKey: this.keypair.publicKey,
    checkCommit: async () => {},
    snapshot: async () => ({ mmrRoot: new Uint8Array(32), startSeq: 0n, leafCount: 0n }),
  };

  /** End this provider's agreement on a bucket: from then on every request to it answers 403 `no_agreement`. */
  endAgreement(bucketId: bigint | number): void {
    this.endedAgreements.add(String(bucketId));
  }

  /** Replace a stored node's data without changing its key (simulates a bad provider). */
  tamper(hash: string, data: Uint8Array): void {
    const node = this.nodes.get(hash.toLowerCase());
    if (!node) throw new Error(`no node ${hash}`);
    node.data = data;
  }

  /** Data roots committed to a bucket, in leaf order. */
  committed(bucketId: bigint | number): string[] {
    return (this.buckets.get(String(bucketId)) ?? []).map((l) => l.dataRoot);
  }

  readonly fetch = (async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const url = new URL(String(input));
    const method = (init?.method ?? "GET").toUpperCase();
    const query = Object.fromEntries(url.searchParams.entries());
    const body = init?.body ? JSON.parse(String(init.body)) : undefined;
    this.calls.push({ method, path: url.pathname, query, body });
    const headers = new Headers(init?.headers);
    const authed = (headers.get("authorization") ?? "").startsWith("Web3Storage ");
    const route = `${method} ${url.pathname}`;
    switch (route) {
      case "GET /info":
        return json(200, { provider_id: this.account, readiness: {}, provider_registration_info: null });
      case "PUT /node":
        return authed ? this.putNode(body) : json(401, { error: "unauthorized" });
      case "POST /commit":
        return authed ? this.commit(body) : json(401, { error: "unauthorized" });
      case "GET /node":
        return this.getNode(query);
      case "GET /read":
        return this.read(query);
      case "GET /commitment":
        return authed ? this.commitment(query) : json(401, { error: "unauthorized" });
      case "GET /mmr_peaks":
        return authed ? this.peaks(query) : json(401, { error: "unauthorized" });
      case "GET /mmr_proof":
        return authed ? this.mmrProof(query) : json(401, { error: "unauthorized" });
      default:
        return json(404, { error: `no route ${route}` });
    }
  }) as typeof fetch;

  private putNode(body: { bucket_id: number; data?: string | null; children?: string[] | null }): Response {
    const agreementError = this.requireAgreement(String(body.bucket_id));
    if (agreementError) return agreementError;
    const parsed = parseNode(body);
    if (!parsed) return json(400, { error: "invalid_node" });
    const hash = toHex(nodeHash(parsed));
    const children = "children" in parsed ? parsed.children.map(toHex) : null;
    if (children) {
      const missing = children.filter((c) => !this.nodes.has(c));
      if (missing.length) return json(400, { error: "children_missing", details: { missing } });
      // Canonical tree: the left subtree is full, of 2^k chunks, and the right has no more bytes.
      const [left, right] = children.map((c) => this.treeSize(c));
      const chunk = BigInt(DEFAULT_CHUNK_SIZE);
      const leftChunks = left / chunk;
      const leftFull = left % chunk === 0n && (leftChunks & (leftChunks - 1n)) === 0n;
      if (!leftFull || right > left) return json(400, { error: "non_canonical_node" });
    } else if ("data" in parsed) {
      if (parsed.data.length === 0) return json(400, { error: "empty_chunk" });
      if (parsed.data.length > DEFAULT_CHUNK_SIZE) return json(400, { error: "chunk_too_large" });
    }
    if (!this.buckets.has(String(body.bucket_id))) this.buckets.set(String(body.bucket_id), []);
    if (!this.nodes.has(hash)) this.nodes.set(hash, { data: "data" in parsed ? parsed.data : new Uint8Array(0), children });
    return json(200, { hash });
  }

  private treeSize(root: string): bigint {
    let size = 0n;
    const stack = [root];
    while (stack.length) {
      const node = this.nodes.get(stack.pop()!);
      if (!node) continue;
      if (node.children) stack.push(...node.children);
      else size += BigInt(node.data.length);
    }
    return size;
  }

  private commit(body: {
    bucket_id: number;
    agreement_id: number;
    leaf_version: number;
    base: { mmr_root: string; start_seq: number; leaf_count: number };
    data_roots: string[];
  }): Response {
    const agreementError = this.requireAgreement(String(body.bucket_id), body.agreement_id);
    if (agreementError) return agreementError;
    if (body.leaf_version !== LEAF_VERSION) {
      return json(400, { error: "unsupported_leaf_version", details: { supported: [LEAF_VERSION] } });
    }
    const { mmr_root, start_seq, leaf_count } = body.base;
    const leaves = this.prefix(String(body.bucket_id), mmr_root, start_seq, leaf_count);
    if (!leaves) return json(400, { error: "unknown_base" });
    const roots = body.data_roots.map((r) => r.toLowerCase());
    const missing = roots.filter((r) => !this.nodes.has(r));
    if (missing.length) return json(400, { error: "root_not_found", details: { missing } });
    for (const dataRoot of roots) {
      leaves.push({ dataRoot, dataSize: this.treeSize(dataRoot) });
    }
    this.buckets.set(String(body.bucket_id), leaves);
    return json(200, { provider_signatures: this.sign(body.bucket_id, leaves) });
  }

  /** `provider_signatures` over the commitment to `leaves`: SCALE `MultiSignature::Sr25519`. */
  private sign(bucketId: number, leaves: Leaf[]): { signer: string; signature: string }[] {
    const payload = commitmentPayload(this.agreement, bucketId, {
      mmrRoot: this.mmrRoot(leaves),
      startSeq: 0n,
      leafCount: BigInt(leaves.length),
    });
    return [{ signer: this.account, signature: toHex(new Uint8Array([1, ...this.keypair.sign(payload)])) }];
  }

  private peakRoots(leaves: Leaf[]): Uint8Array[] {
    return mmrPeaks(leaves.map(leafHash)).map((p) => p.levels[p.levels.length - 1][0]);
  }

  private mmrRoot(leaves: Leaf[]): Uint8Array {
    return bagPeaks(this.peakRoots(leaves));
  }

  /** The first `leafCount` leaves of the bucket's MMR, if they have the root `mmrRoot` at `start_seq` 0. */
  private prefix(bucketId: string, mmrRoot: string, startSeq: number, leafCount: number): Leaf[] | null {
    const leaves = (this.buckets.get(bucketId) ?? []).slice(0, leafCount);
    const match = startSeq === 0 && leaves.length === leafCount && toHex(this.mmrRoot(leaves)) === mmrRoot.toLowerCase();
    return match ? leaves : null;
  }

  /**
   * `require_agreement`: the provider has an agreement on the bucket. With
   * `agreementId`, `require_primary_agreement`: it is that agreement.
   */
  private requireAgreement(bucketId: string, agreementId?: number): Response | null {
    if (this.endedAgreements.has(bucketId)) {
      return json(403, { error: "no_agreement", details: { bucket_id: Number(bucketId) } });
    }
    if (agreementId !== undefined && agreementId !== this.agreement.agreementId) {
      return json(400, {
        error: "unknown_agreement",
        details: { bucket_id: Number(bucketId), agreement_id: agreementId },
      });
    }
    return null;
  }

  /** `require_bucket`: the query names a bucket the provider has an agreement on and data for. */
  private requireBucket(bucketId: string | undefined): Response | null {
    if (bucketId === undefined) return json(400, { error: "bucket_id_required" });
    return this.requireAgreement(bucketId) ?? (this.buckets.has(bucketId) ? null : json(404, { error: "bucket_not_found" }));
  }

  private getNode(query: Record<string, string>): Response {
    const hash = query.hash;
    const bucketError = this.requireBucket(query.bucket_id);
    if (bucketError) return bucketError;
    const node = this.nodes.get(hash.toLowerCase());
    if (!node) return json(404, { error: "not_found" });
    return json(
      200,
      node.children ? { hash, data: null, children: node.children } : { hash, data: bytesToBase64(node.data), children: null },
    );
  }

  /** Chunk hashes under `root` in order (`collect_leaves`). */
  private chunkHashes(root: string): string[] {
    const out: string[] = [];
    const stack = [root];
    while (stack.length) {
      const hash = stack.pop()!;
      const node = this.nodes.get(hash);
      if (!node) continue;
      if (node.children) stack.push(...[...node.children].reverse());
      else out.push(hash);
    }
    return out;
  }

  private read(query: Record<string, string>): Response {
    const bucketError = this.requireBucket(query.bucket_id);
    if (bucketError) return bucketError;
    const isUint = (v: string | undefined) => v !== undefined && /^\d+$/.test(v);
    if (!isUint(query.offset) || !isUint(query.length)) return json(400, { error: "invalid_query" });
    const dataRoot = query.data_root;
    const hashes = this.chunkHashes(dataRoot.toLowerCase());
    // The chunk size is the size of the first chunk; only the last is shorter.
    const first = hashes.length > 0 ? this.nodes.get(hashes[0])!.data.length : 1;
    const chunkSize = BigInt(Math.max(first, 1));
    const offset = BigInt(query.offset);
    const start = Number(offset / chunkSize);
    const length = BigInt(query.length);
    const last = length === 0n ? start : Number((offset + length + chunkSize - 1n) / chunkSize);
    const end = Math.min(last, start + MAX_READ_CHUNKS, hashes.length);
    const tree = levels(hashes.map(hexToBytes));
    const chunks = [];
    let bytes = 0;
    for (let i = start; i < end; i++) {
      const data = this.nodes.get(hashes[i])!.data;
      if (chunks.length > 0 && bytes + data.length > MAX_READ_BYTES) break;
      bytes += data.length;
      const proof: string[] = [];
      let idx = i;
      for (const level of tree.slice(0, -1)) {
        // An odd last node moves up without a sibling.
        if ((idx ^ 1) < level.length) proof.push(toHex(level[idx ^ 1]));
        idx >>= 1;
      }
      chunks.push({ hash: toHex(hashLeaf(data)), data: bytesToBase64(data), proof });
    }
    return json(200, { start_chunk: start, chunk_count: hashes.length, chunks });
  }

  private commitment(query: Record<string, string>): Response {
    const bucketId = query.bucket_id;
    if (!/^\d+$/.test(query.agreement_id ?? "")) return json(400, { error: "invalid_query" });
    const bucketError = this.requireBucket(bucketId) ?? this.requireAgreement(bucketId, Number(query.agreement_id));
    if (bucketError) return bucketError;
    const leaves = this.buckets.get(bucketId)!;
    return json(200, {
      bucket_id: Number(bucketId),
      agreement_id: this.agreement.agreementId,
      mmr_root: toHex(this.mmrRoot(leaves)),
      start_seq: 0,
      leaf_count: leaves.length,
      provider_signatures: this.sign(Number(bucketId), leaves),
    });
  }

  /** `GET /mmr_peaks`: the peaks of the current MMR, or of the prefix the query's commitment names. */
  private peaks(query: Record<string, string>): Response {
    const bucketId = query.bucket_id;
    const bucketError = this.requireBucket(bucketId);
    if (bucketError) return bucketError;
    const leaves =
      query.mmr_root === undefined
        ? this.buckets.get(bucketId)!
        : this.prefix(bucketId, query.mmr_root, Number(query.start_seq), Number(query.leaf_count));
    if (!leaves) return json(404, { error: "unknown_commitment" });
    return json(200, {
      bucket_id: Number(bucketId),
      mmr_root: toHex(this.mmrRoot(leaves)),
      peaks: this.peakRoots(leaves).map(toHex),
    });
  }

  private mmrProof(query: Record<string, string>): Response {
    const { bucket_id, leaf_index, mmr_root, start_seq, leaf_count } = query;
    if (!(leaf_index && mmr_root && start_seq && leaf_count)) return json(400, { error: "invalid_query" });
    const bucketError = this.requireBucket(bucket_id);
    if (bucketError) return bucketError;
    const held = this.buckets.get(bucket_id)!;
    const start = Number(start_seq);
    const end = start + Number(leaf_count);
    if (end > held.length) return json(404, { error: "leaves_not_held" });
    const leaves = held.slice(start, end);
    const leafIndex = Number(leaf_index);
    const leaf = leaves[leafIndex];
    if (!leaf || toHex(this.mmrRoot(leaves)) !== mmr_root.toLowerCase())
      return json(404, { error: "commitment_not_reproducible" });
    const peaks = mmrPeaks(leaves.map(leafHash));
    const peakIndex = peaks.findIndex((p) => leafIndex >= p.start && leafIndex < p.start + p.size);
    const peakRoots = peaks.map((p) => p.levels[p.levels.length - 1][0]);
    const items = peakRoots.slice(0, peakIndex);
    let idx = leafIndex - peaks[peakIndex].start;
    for (const level of peaks[peakIndex].levels.slice(0, -1)) {
      items.push(level[idx ^ 1]);
      idx >>= 1;
    }
    if (peakIndex + 1 < peaks.length) items.push(bagPeaks(peakRoots.slice(peakIndex + 1)));
    return json(200, {
      leaf: {
        leaf_version: LEAF_VERSION,
        data_root: leaf.dataRoot,
        data_size: Number(leaf.dataSize),
      },
      items: items.map(toHex),
    });
  }
}
