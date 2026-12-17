// SPDX-License-Identifier: Apache-2.0

/**
 * Provider-node HTTP helpers — the off-chain half of flows the pallet
 * wrappers complete. Platform-neutral (btoa/atob-based base64), so browser
 * consumers can typecheck and use these directly.
 */

import { secp256k1 } from "@noble/curves/secp256k1.js";
import { keccak_256 } from "@noble/hashes/sha3.js";
import { ecdsa, ed25519, sr25519 } from "@polkadot-labs/hdkd-helpers";
import {
  bagPeaks,
  base64ToBytes,
  bytesEq,
  bytesToBase64,
  chunkCount,
  CidMismatchError,
  concatBytes,
  createLimiter,
  DEFAULT_CHUNK_SIZE,
  hashChildren,
  hashLeaf,
  hexToBytes,
  HttpError,
  httpErrorFromBody,
  httpFetch,
  LEAF_VERSION,
  merkleRoot,
  merkleTree,
  mmrAppend,
  nodeHash,
  parseNode,
  signProviderRequest,
  splitChunks,
  u64le,
  verifyChunkProof,
  verifyConsistencyProof,
  type MmrCommitment,
  type MmrConsistencyProof,
  type MmrProof,
  type ProviderRequestSigner,
  type TreeNode,
} from "@web3-storage/core";

import { asHex, toHex } from "./address.js";
import type { ChainSigner } from "./signers.js";

export interface ProviderFetchOpts extends ProviderHttpOpts {
  method?: string;
  /**
   * Query params. `bigint` is accepted so u64 ids (bucket/leaf/chunk) reach
   * the URL via `String(bigint)` — exact at any size, unlike `Number(bigint)`
   * which would round above 2^53. serde_urlencoded parses the decimal string
   * straight back into u64 provider-side.
   */
  params?: Record<string, string | number | bigint>;
  body?: unknown;
  /**
   * When set, attach the signed `Authorization` header the provider verifies
   * (`crates/providers/auth`) for a bucket-scoped, role-gated request
   * (`PUT /node`, `POST /commit`, …). Omit for public/read endpoints.
   */
  sign?: { signer: ProviderRequestSigner; bucketId: bigint | number };
}

/** Transport options shared by the provider HTTP helpers. */
export interface ProviderHttpOpts {
  /** `fetch` implementation (tests inject a fake provider here). */
  fetch?: typeof fetch;
  signal?: AbortSignal;
  /**
   * Attempts on a 5xx or network error (default 1: no retry). Only
   * idempotent requests should retry.
   */
  retries?: number;
}

/**
 * Send one JSON request to the provider node and return the parsed JSON
 * body. Throws {@link HttpError} (with the status) on a non-2xx response.
 */
export async function providerFetch(
  providerUrl: string,
  path: string,
  opts: ProviderFetchOpts = {},
): Promise<any> {
  const url = new URL(path, providerUrl);
  if (opts.params) {
    for (const [k, v] of Object.entries(opts.params)) url.searchParams.set(k, String(v));
  }
  const method = opts.method || "GET";
  const headers: Record<string, string> = {};
  if (opts.body) headers["Content-Type"] = "application/json";
  // auth.rs reconstructs the message from the upper-case HTTP verb; signing with
  // anything else would fail verification.
  if (opts.sign)
    Object.assign(headers, await signProviderRequest(opts.sign.signer, method.toUpperCase(), opts.sign.bucketId));
  const resp = await httpFetch(
    url.toString(),
    {
      method,
      headers: Object.keys(headers).length ? headers : undefined,
      body: opts.body ? JSON.stringify(opts.body) : undefined,
      signal: opts.signal,
    },
    { retries: opts.retries ?? 1, fetchImpl: opts.fetch },
  );
  if (!resp.ok) {
    const body = await resp.text();
    const { code, details } = httpErrorFromBody(resp.status, body, path);
    throw new HttpError(resp.status, `${path}: ${resp.status} ${body}`, code, details);
  }
  return resp.json();
}

export interface ProviderNodeReadiness {
  /** The node holds a signing keypair (from --keyfile). */
  signing_configured: boolean;
  /** The node has synced its on-chain registration from a finalized block. */
  provider_info_loaded: boolean;
}

export interface ProviderNodeInfo {
  // Older nodes do not send `status`, `version` and `leaf_versions`.
  /** `healthy` whenever the node answers. */
  status?: string;
  /** Release version and commit of the node binary. */
  version?: string;
  /** `MmrLeaf.leaf_version` values `/commit` accepts. */
  leaf_versions?: number[];
  provider_id?: string;
  readiness: ProviderNodeReadiness;
  /**
   * The provider's on-chain registration as the node currently sees it; `null`
   * until `readiness.provider_info_loaded`.
   */
  provider_registration_info: {
    settings: { price_per_byte: string | number | bigint; min_agreement_bytes: string | number | bigint };
  } | null;
}

/**
 * GET the provider node's `/info`: status, release version, leaf versions,
 * readiness flags and the on-chain registration it has synced. The node syncs
 * chain state asynchronously and rejects `/negotiate` with
 * `503 ChainStateNotReady` until ready, so callers that register-then-negotiate
 * should gate on this (see `ensureProviderRegistered`).
 */
export async function getProviderNodeInfo(
  providerUrl: string,
  opts: ProviderHttpOpts = {},
): Promise<ProviderNodeInfo> {
  return providerFetch(providerUrl, "/info", opts);
}

export interface PutChunkResult {
  hash: string;
  cid: Uint8Array;
  size: bigint;
  data: Uint8Array;
}

/**
 * PUT a single chunk to the provider without a commit. The chunk is not part
 * of the bucket's MMR until a `/commit` names a data root that contains it.
 *
 * `signer` authenticates the `PUT /node` request; it must hold a Writer/Admin
 * role on `bucketId` (the provider always enforces this).
 *
 * Throws `RangeError` for a chunk above `DEFAULT_CHUNK_SIZE`, before any request.
 */
export async function putChunk(
  providerUrl: string,
  bucketId: bigint | number,
  data: Uint8Array | string,
  signer: ChainSigner,
): Promise<PutChunkResult> {
  const bytes = data instanceof Uint8Array ? data : new TextEncoder().encode(data);
  if (bytes.length > DEFAULT_CHUNK_SIZE) {
    throw new RangeError(
      `chunk is ${bytes.length} bytes, above the ${DEFAULT_CHUNK_SIZE} byte maximum; split the data into ${DEFAULT_CHUNK_SIZE} byte chunks`,
    );
  }
  const cid = hashLeaf(bytes);
  await putNode(providerUrl, bucketId, cid, { data: bytes }, signer, { retries: 1 });
  return { hash: toHex(cid), cid, size: BigInt(bytes.length), data: bytes };
}

/**
 * PUT the internal node over the child hashes `left` and `right`. Both
 * children must already exist on the provider. Returns the node hash.
 *
 * `signer` authenticates the `PUT /node` request; it must hold a Writer/Admin
 * role on `bucketId`.
 */
export async function putInternalNode(
  providerUrl: string,
  bucketId: bigint | number,
  left: Uint8Array,
  right: Uint8Array,
  signer: ChainSigner,
): Promise<{ hash: string; cid: Uint8Array }> {
  const cid = hashChildren(left, right);
  await putNode(providerUrl, bucketId, cid, { children: [left, right] }, signer, { retries: 1 });
  return { hash: toHex(cid), cid };
}

/**
 * The provider's agreement on a bucket: the values the commitment endpoints
 * and the check of the provider's signature need. `getProviderAgreement`
 * reads it from chain.
 */
export interface ProviderAgreement {
  /** `StorageAgreements(bucket, provider).agreement_id`. */
  agreementId: number;
  /** Genesis hash of the chain, 32 bytes. */
  genesisHash: Uint8Array;
  /** The provider's registered `public_key`. */
  providerPublicKey: Uint8Array;
  /**
   * The chain checks of a commit under this agreement. Each commit runs it
   * and throws when it throws; a {@link BaseSupersededError} makes the
   * commit run again with the snapshot as base. `getProviderAgreement` sets
   * it to `checkCommit` of the pallet wrappers.
   */
  checkCommit(commit: ProviderCommit): Promise<void>;
  /**
   * The bucket's on-chain snapshot, or the empty MMR at `start_seq` 0 if it
   * has none. A commit that the provider answers with `base_superseded`
   * runs again with it as base. `getProviderAgreement` sets it to
   * `getSnapshot` of the pallet wrappers.
   */
  snapshot(): Promise<MmrCommitment>;
}

/**
 * A commitment does not contain the bucket's on-chain snapshot `snapshot`:
 * it has another `start_seq` or fewer leaves, so the chain gives no
 * guarantee for it. Commit again with the snapshot as base.
 */
export class BaseSupersededError extends Error {
  constructor(
    readonly snapshot: MmrCommitment,
    message: string,
  ) {
    super(message);
    this.name = "BaseSupersededError";
  }
}

/**
 * A commitment and the provider's signature over it: the result of a commit
 * ({@link uploadChunk}) or of `GET /checkpoint-signature`.
 */
export type ProviderCommit = {
  /**
   * Id of the provider's agreement on the bucket. `provider_signature` is
   * over the commitment under this id; `challenge_offchain` takes both.
   */
  agreement_id: number;
  mmr_root: string;
  start_seq: number | string;
  leaf_count: number | string;
  provider_signature: string;
  /**
   * Proof that the MMR of the snapshot named in `GET /checkpoint-signature`
   * is a prefix of this commitment's MMR, verified. Present when this
   * commitment appends to that snapshot and the snapshot has leaves.
   */
  consistency_proof?: ProviderConsistencyProof;
};

/** `storage_primitives::MmrConsistencyProof` as the provider sends it: 0x-hex hashes. */
export type ProviderConsistencyProof = { prev_peaks: string[]; items: string[] };

/** The decoded form of `proof`. */
export function decodeConsistencyProof(proof: ProviderConsistencyProof): MmrConsistencyProof {
  return { prevPeaks: proof.prev_peaks.map(hexToBytes), items: proof.items.map(hexToBytes) };
}

/** A commit's result: the commitment the client computed and the provider's signature over it. */
export type CommitResponse = ProviderCommit & {
  /** MMR leaf index of each committed data root, in request order. */
  leaf_indices: number[];
};

/** `CommitmentPayload::CURRENT_VERSION` of `storage_primitives`. */
const COMMITMENT_PAYLOAD_VERSION = 2;

/**
 * The bytes a provider signs for `commitment`: SCALE `CommitmentPayload {
 * version, genesis_hash, bucket_id, agreement_id, commitment }` of
 * `storage_primitives`.
 */
export function commitmentPayload(
  agreement: ProviderAgreement,
  bucketId: bigint | number,
  commitment: MmrProofCommitment,
): Uint8Array {
  const agreementId = new Uint8Array(4);
  new DataView(agreementId.buffer).setUint32(0, agreement.agreementId, true);
  return concatBytes(
    Uint8Array.of(COMMITMENT_PAYLOAD_VERSION),
    agreement.genesisHash,
    u64le(BigInt(bucketId)),
    agreementId,
    commitment.mmrRoot,
    u64le(commitment.startSeq),
    u64le(commitment.leafCount),
  );
}

/**
 * The schemes of `sp_runtime::MultiSignature` in SCALE variant order, with
 * the length of the inner signature.
 */
const MULTI_SIGNATURE_SCHEMES = [
  { name: "Ed25519", sigLen: 64 },
  { name: "Sr25519", sigLen: 64 },
  { name: "Ecdsa", sigLen: 65 },
  { name: "Eth", sigLen: 65 },
] as const;

export type SignatureScheme = (typeof MULTI_SIGNATURE_SCHEMES)[number]["name"];

/**
 * Split a provider signature — 0x-hex of a SCALE-encoded `MultiSignature`,
 * the wire format of every provider-node signing endpoint — into its scheme
 * and the inner signature. Throws for an unknown variant byte or an inner
 * signature of the wrong length.
 */
export function parseMultiSignature(sigHex: string): { scheme: SignatureScheme; signature: Uint8Array } {
  const bytes = hexToBytes(sigHex);
  if (bytes.length < 1) {
    throw new Error("signature too short to contain a MultiSignature variant byte");
  }
  const variant = MULTI_SIGNATURE_SCHEMES[bytes[0]];
  if (!variant) {
    throw new Error(`unknown MultiSignature variant byte: ${bytes[0]}`);
  }
  const signature = bytes.subarray(1);
  if (signature.length !== variant.sigLen) {
    throw new Error(`${variant.name} signature must be ${variant.sigLen} bytes, got ${signature.length}`);
  }
  return { scheme: variant.name, signature };
}

/**
 * The `Eth` scheme: secp256k1 over keccak-256 of the message, as
 * `sp_core::ecdsa::KeccakPair` signs. The signature is `r || s || v`.
 */
const eth = {
  verify(signature: Uint8Array, message: Uint8Array, publicKey: Uint8Array): boolean {
    const recovered = new Uint8Array(65);
    recovered[0] = signature[64];
    recovered.set(signature.subarray(0, 64), 1);
    return secp256k1.verify(recovered, keccak_256(message), publicKey, { prehash: false, format: "recovered" });
  },
};

const SIGNATURE_VERIFIERS = { Ed25519: ed25519, Sr25519: sr25519, Ecdsa: ecdsa, Eth: eth };

/**
 * Whether `signatureHex` (0x-hex of a SCALE `MultiSignature`) is a signature
 * over `message` by the provider's registered `publicKey`. `false` for a
 * malformed signature or a key of the wrong length.
 */
export function verifyProviderSignature(publicKey: Uint8Array, signatureHex: string, message: Uint8Array): boolean {
  try {
    const { scheme, signature } = parseMultiSignature(signatureHex);
    return SIGNATURE_VERIFIERS[scheme].verify(signature, message, publicKey);
  } catch {
    return false;
  }
}

/**
 * The signature of a `provider_signatures` list. A physical provider returns
 * one entry. Throws for a list of another length: this client does not
 * support virtual providers.
 */
function soleProviderSignature(res: { provider_signatures?: { signer: string; signature: string }[] }): string {
  const signatures = res.provider_signatures;
  if (!Array.isArray(signatures) || signatures.length !== 1) {
    throw new Error("Provider response does not have exactly one entry in `provider_signatures`");
  }
  return signatures[0].signature;
}

/**
 * PUT a chunk to the provider and commit it as one MMR leaf under
 * `agreement`, like {@link commitDataRoots}. Returns the chunk hash, original
 * bytes, and the commit result.
 *
 * `signer` authenticates the `PUT /node` and `POST /commit` requests; it must
 * hold a Writer/Admin role on `bucketId` (the provider always enforces this).
 *
 * Throws `RangeError` for a leaf above `DEFAULT_CHUNK_SIZE`, before any request.
 */
export async function uploadChunk(
  providerUrl: string,
  bucketId: bigint | number,
  data: Uint8Array | string,
  signer: ChainSigner,
  agreement: ProviderAgreement,
): Promise<{ hash: string; data: Uint8Array; commit: CommitResponse }> {
  const { hash, data: bytes } = await putChunk(providerUrl, bucketId, data, signer);
  const commit = await commitLeaves(providerUrl, bucketId, [{ dataRoot: hash, size: bytes.length }], signer, agreement);
  return { hash, data: bytes, commit };
}

/**
 * Download a node by hash and verify it: a chunk's bytes must hash as a leaf,
 * and an internal node's two children must hash as a node over them. Returns
 * `{ data }` for a chunk or `{ children: [left, right] }` for an internal node.
 * Throws {@link CidMismatchError} otherwise.
 */
export async function downloadNode(
  providerUrl: string,
  bucketId: bigint | number,
  hashHex: string,
): Promise<TreeNode> {
  const body = await providerFetch(providerUrl, "/node", { params: { bucket_id: bucketId, hash: hashHex } });
  const expected = asHex(hashHex).toLowerCase();
  const node = parseNode(body);
  if (!node) throw new CidMismatchError(expected, "malformed node");
  const actual = toHex(nodeHash(node));
  if (actual !== expected) throw new CidMismatchError(expected, actual);
  return node;
}

/**
 * Download a chunk by hash and verify it. Throws {@link CidMismatchError} when
 * the bytes do not hash to `chunkHashHex`, and `Error` when the hash names an
 * internal node; use {@link downloadNode} for those.
 */
export async function downloadChunk(
  providerUrl: string,
  bucketId: bigint | number,
  chunkHashHex: string,
): Promise<Uint8Array> {
  const node = await downloadNode(providerUrl, bucketId, chunkHashHex);
  if (!("data" in node)) {
    throw new Error(`${chunkHashHex} is an internal node, not a chunk; use downloadNode`);
  }
  return node.data;
}

/**
 * `GET /checkpoint-signature`: the provider's current commitment for the
 * bucket under its agreement `agreementId`, with its signature.
 *
 * `signer` authenticates the request — `GET /checkpoint-signature` is
 * Reader-gated on private buckets (anonymous works only while the bucket is
 * public), so pass the member fetching the signature.
 *
 * `prev` is the bucket's on-chain snapshot. When the provider's commitment
 * appends to it, the result has the `consistency_proof` that `checkpoint`
 * needs. Throws if that proof does not verify.
 */
export async function fetchCheckpointSignature(
  providerUrl: string,
  bucketId: bigint | number,
  agreementId: number,
  signer?: ChainSigner,
  prev?: MmrProofCommitment,
): Promise<ProviderCommit> {
  const res = await providerFetch(providerUrl, "/checkpoint-signature", {
    params: {
      bucket_id: bucketId,
      agreement_id: agreementId,
      ...(prev && { prev_start_seq: prev.startSeq, prev_leaf_count: prev.leafCount }),
    },
    sign: signer ? { signer: signer.signer, bucketId } : undefined,
  });
  const commit: ProviderCommit = {
    agreement_id: res.agreement_id,
    mmr_root: res.mmr_root,
    start_seq: res.start_seq,
    leaf_count: res.leaf_count,
    provider_signature: soleProviderSignature(res),
  };
  const proof: ProviderConsistencyProof | undefined = res.consistency_proof ?? undefined;
  if (prev && proof) {
    const next = {
      mmrRoot: hexToBytes(res.mmr_root),
      startSeq: BigInt(res.start_seq),
      leafCount: BigInt(res.leaf_count),
    };
    if (!verifyConsistencyProof(decodeConsistencyProof(proof), prev, next)) {
      throw new Error(`Provider consistency proof for bucket ${bucketId} does not verify against the snapshot`);
    }
    commit.consistency_proof = proof;
  }
  return commit;
}

// ── Blobs: upload, commit, read ─────────────────────────────────────────────
// A blob of any size is stored as its 256 KiB chunks plus the internal nodes
// of its Merkle tree (`storage_primitives::merkle_tree`). Its
// CID is the tree root (`computeDataRoot`). Blob reads are unauthenticated:
// a blob's hash and its bucket id are enough to read it ("Read access at
// Layer 0" in docs/design/scalable-web3-storage.md).

/** Parallel requests per batch in the blob helpers. */
const BLOB_CONCURRENCY = 4;
/** Attempts for idempotent requests (`PUT /node` and reads). */
const IDEMPOTENT_RETRIES = 3;

/**
 * `PUT /node`: store `node`. The request has no hash: the provider computes
 * it and returns it. Throws {@link CidMismatchError} when that hash is not
 * `hash`, the one the client computed.
 */
async function putNode(
  providerUrl: string,
  bucketId: bigint | number,
  hash: Uint8Array,
  node: TreeNode,
  signer: ChainSigner,
  opts: ProviderHttpOpts,
): Promise<void> {
  const res = await providerFetch(providerUrl, "/node", {
    method: "PUT",
    body: {
      bucket_id: Number(bucketId),
      ...("data" in node
        ? { data: bytesToBase64(node.data) }
        : { children: node.children.map((c) => toHex(c)) }),
    },
    sign: { signer: signer.signer, bucketId },
    retries: opts.retries ?? IDEMPOTENT_RETRIES,
    fetch: opts.fetch,
    signal: opts.signal,
  });
  const expected = toHex(hash);
  if (typeof res.hash !== "string" || res.hash.toLowerCase() !== expected) {
    throw new CidMismatchError(expected, String(res.hash));
  }
}

export interface UploadBlobResult {
  /** The blob's CID (`data_root`), 0x-hex. */
  dataRoot: string;
  size: number;
  /** Leaf hash of each chunk, in order. */
  chunkHashes: Uint8Array[];
}

/**
 * Store a blob of any size with `PUT /node`: every chunk, then the internal
 * nodes of its Merkle tree, bottom-up. Does not commit; pass the
 * returned `dataRoot` and `size` to {@link commitDataRoots}.
 *
 * `signer` must hold a Writer or Admin role on `bucketId`. Throws for empty
 * `bytes` before any request: empty data has no chunk tree.
 */
export async function uploadBlob(
  providerUrl: string,
  bucketId: bigint | number,
  bytes: Uint8Array,
  signer: ChainSigner,
  opts: ProviderHttpOpts = {},
): Promise<UploadBlobResult> {
  if (bytes.length === 0) throw new Error("empty data has no chunk tree");
  const chunks = splitChunks(bytes);
  const hashes = chunks.map(hashLeaf);
  const { root, nodes } = merkleTree(hashes);
  const sent = new Set<string>();
  const once = <T>(items: T[], hashOf: (item: T) => Uint8Array): T[] =>
    items.filter((item) => {
      const key = toHex(hashOf(item));
      if (sent.has(key)) return false;
      sent.add(key);
      return true;
    });

  const leaves = once(
    chunks.map((data, i) => ({ data, hash: hashes[i] })),
    (c) => c.hash,
  );
  const limit = createLimiter(BLOB_CONCURRENCY);
  await Promise.all(
    leaves.map((c) => limit(() => putNode(providerUrl, bucketId, c.hash, { data: c.data }, signer, opts))),
  );
  // `nodes` is level by level; a level can go up once the one below is stored.
  // A level of `width` hashes has `floor(width / 2)` nodes; an odd last hash
  // moves up unchanged.
  let offset = 0;
  for (let width = hashes.length; width > 1; width = Math.ceil(width / 2)) {
    const count = Math.floor(width / 2);
    const level = once(nodes.slice(offset, offset + count), (n) => n.hash);
    offset += count;
    await Promise.all(
      level.map((n) =>
        limit(() => putNode(providerUrl, bucketId, n.hash, { children: [n.left, n.right] }, signer, opts)),
      ),
    );
  }
  return { dataRoot: toHex(root), size: bytes.length, chunkHashes: hashes };
}

export interface CommitResult {
  /** Id of the provider's agreement that `providerSignature` is under. */
  agreementId: number;
  mmrRoot: string;
  startSeq: bigint;
  /** Leaves in the bucket's MMR after the commit. */
  leafCount: bigint;
  /** MMR leaf index of each committed data root, in request order. */
  leafIndices: bigint[];
  providerSignature: string;
}

/** A blob to commit: its data root and its length in bytes. */
export interface CommitLeaf {
  dataRoot: string | Uint8Array;
  size: bigint | number;
}

/** Commit attempts when another writer commits between the read of the base and the request. */
const COMMIT_ATTEMPTS = 3;

/**
 * Append `leaves` to the bucket's MMR, in order, with `POST /commit`. Each
 * data root must already be stored.
 *
 * The client reads the provider's commitment and its MMR peaks, checks the
 * peaks against the commitment, appends the leaves and computes the
 * resulting commitment. The provider returns only a signature; the client
 * verifies it over its own commitment with `agreement.providerPublicKey` and
 * throws if it does not verify. The client does not retry the request on a
 * lost response. When the provider answers `unknown_base`, the client reads
 * the base again and repeats the request. The commit then runs
 * `agreement.checkCommit`. When the result does not extend the bucket's
 * on-chain snapshot, the provider answers `base_superseded` or `checkCommit`
 * throws a {@link BaseSupersededError}: the client commits again with the
 * snapshot as base. It throws when no attempt gives a commitment that passes
 * these checks.
 */
async function commitLeaves(
  providerUrl: string,
  bucketId: bigint | number,
  leaves: CommitLeaf[],
  signer: ChainSigner,
  agreement: ProviderAgreement,
  opts: Omit<ProviderHttpOpts, "retries"> = {},
): Promise<CommitResponse> {
  // `null`: commit on the provider's commitment.
  let snapshot: MmrCommitment | null = null;
  for (let attempt = 0; attempt < COMMIT_ATTEMPTS; attempt++) {
    const committed = await commitOn(providerUrl, bucketId, leaves, signer, agreement, snapshot, opts);
    if (committed === "unknown_base") {
      snapshot = null;
      continue;
    }
    if (committed === "base_superseded") {
      snapshot = await agreement.snapshot();
      continue;
    }
    if (!committed) continue;
    try {
      await agreement.checkCommit(committed);
      return committed;
    } catch (err) {
      if (!(err instanceof BaseSupersededError)) throw err;
      snapshot = err.snapshot;
    }
  }
  throw new Error(
    `No commit for bucket ${bucketId}: in every attempt the provider's commitment changed, its MMR peaks did not match it, or the result did not extend the on-chain snapshot`,
  );
}

/**
 * One commit attempt on `snapshot`, or on the provider's current commitment
 * when it is `null`. `null` when the provider's peaks are not the peaks of
 * the base, for the provider's commitment because it committed between the
 * two reads.
 */
async function commitOn(
  providerUrl: string,
  bucketId: bigint | number,
  leaves: CommitLeaf[],
  signer: ChainSigner,
  agreement: ProviderAgreement,
  snapshot: MmrCommitment | null,
  opts: Omit<ProviderHttpOpts, "retries">,
): Promise<CommitResponse | "unknown_base" | "base_superseded" | null> {
  const read = { fetch: opts.fetch, signal: opts.signal, signer };
  const current = snapshot ? null : await getCommitment(providerUrl, bucketId, agreement.agreementId, read);
  const base = snapshot ?? current ?? { mmrRoot: new Uint8Array(32), startSeq: 0n, leafCount: 0n };
  let peaks = base.leafCount > 0n ? await getMmrPeaks(providerUrl, bucketId, { ...read, commitment: snapshot }) : [];
  const peakCount = [...base.leafCount.toString(2)].filter((bit) => bit === "1").length;
  if (peaks.length !== peakCount || !bytesEq(bagPeaks(peaks), base.mmrRoot)) return null;

  let leafCount = base.leafCount;
  for (const leaf of leaves) {
    const dataRoot = typeof leaf.dataRoot === "string" ? hexToBytes(leaf.dataRoot) : leaf.dataRoot;
    peaks = mmrAppend(peaks, leafCount, { leafVersion: LEAF_VERSION, dataRoot, dataSize: BigInt(leaf.size) });
    leafCount += 1n;
  }
  const commitment = { mmrRoot: bagPeaks(peaks), startSeq: base.startSeq, leafCount };

  let res: any;
  try {
    res = await providerFetch(providerUrl, "/commit", {
      method: "POST",
      body: {
        bucket_id: Number(bucketId),
        agreement_id: agreement.agreementId,
        leaf_version: LEAF_VERSION,
        base: {
          mmr_root: toHex(base.mmrRoot),
          start_seq: Number(base.startSeq),
          leaf_count: Number(base.leafCount),
        },
        data_roots: leaves.map((leaf) => asHex(leaf.dataRoot)),
      },
      sign: { signer: signer.signer, bucketId },
      fetch: opts.fetch,
      signal: opts.signal,
    });
  } catch (err) {
    if (err instanceof HttpError && (err.code === "unknown_base" || err.code === "base_superseded")) return err.code;
    throw err;
  }
  const signature = soleProviderSignature(res);
  if (!verifyProviderSignature(agreement.providerPublicKey, signature, commitmentPayload(agreement, bucketId, commitment))) {
    throw new Error(`Provider signature over the commitment for bucket ${bucketId} does not verify`);
  }
  return {
    agreement_id: agreement.agreementId,
    mmr_root: toHex(commitment.mmrRoot),
    start_seq: Number(commitment.startSeq),
    leaf_count: Number(commitment.leafCount),
    leaf_indices: leaves.map((_, i) => Number(base.leafCount) + i),
    provider_signature: signature,
  };
}

/**
 * `GET /mmr_peaks`: the peaks, left to right, of the MMR of `opts.commitment`,
 * or of the provider's current MMR for the bucket.
 */
async function getMmrPeaks(
  providerUrl: string,
  bucketId: bigint | number,
  opts: ProviderHttpOpts & { signer?: ChainSigner; commitment?: MmrCommitment | null },
): Promise<Uint8Array[]> {
  const params: Record<string, string | number | bigint> = { bucket_id: bucketId };
  if (opts.commitment) {
    params.mmr_root = toHex(opts.commitment.mmrRoot);
    params.start_seq = opts.commitment.startSeq;
    params.leaf_count = opts.commitment.leafCount;
  }
  const res = await providerFetch(providerUrl, "/mmr_peaks", {
    params,
    sign: opts.signer ? { signer: opts.signer.signer, bucketId } : undefined,
    retries: opts.retries ?? IDEMPOTENT_RETRIES,
    fetch: opts.fetch,
    signal: opts.signal,
  });
  return (res.peaks as string[]).map(hexToBytes);
}

/**
 * Append `leaves` to the bucket's MMR, in order, under `agreement`. Each data
 * root must already be stored. The client computes the resulting commitment
 * and verifies the provider's signature over it; a signature that does not
 * verify throws. It then runs the chain checks of the commit
 * (`agreement.checkCommit`) and throws when the commitment is void.
 *
 * `signer` must hold a Writer or Admin role on `bucketId`.
 */
export async function commitDataRoots(
  providerUrl: string,
  bucketId: bigint | number,
  leaves: CommitLeaf[],
  signer: ChainSigner,
  agreement: ProviderAgreement,
  opts: Omit<ProviderHttpOpts, "retries"> = {},
): Promise<CommitResult> {
  const res = await commitLeaves(providerUrl, bucketId, leaves, signer, agreement, opts);
  return {
    agreementId: res.agreement_id,
    mmrRoot: res.mmr_root,
    startSeq: BigInt(res.start_seq),
    leafCount: BigInt(res.leaf_count),
    leafIndices: res.leaf_indices.map((i) => BigInt(i)),
    providerSignature: res.provider_signature,
  };
}

export interface BucketCommitment {
  agreementId: number;
  mmrRoot: Uint8Array;
  startSeq: bigint;
  leafCount: bigint;
  providerSignature: string;
}

/**
 * `GET /commitment`: the provider's current MMR commitment for the bucket
 * under its agreement `agreementId`, with its signature. The provider answers
 * only for its unexpired primary agreement.
 * Returns `null` when the provider has no data for the bucket yet (404).
 * Throws an `HttpError` with status 403 (`no_agreement`) when the provider
 * has no agreement on the bucket, so a bucket the provider dropped does not
 * read as empty.
 *
 * The read is Reader-gated on a private bucket: pass a member as `opts.signer`.
 * Anonymous works only while the bucket is public.
 */
export async function getCommitment(
  providerUrl: string,
  bucketId: bigint | number,
  agreementId: number,
  opts: ProviderHttpOpts & { signer?: ChainSigner } = {},
): Promise<BucketCommitment | null> {
  let res: any;
  try {
    res = await providerFetch(providerUrl, "/commitment", {
      params: { bucket_id: bucketId, agreement_id: agreementId },
      sign: opts.signer ? { signer: opts.signer.signer, bucketId } : undefined,
      retries: opts.retries ?? IDEMPOTENT_RETRIES,
      fetch: opts.fetch,
      signal: opts.signal,
    });
  } catch (err) {
    if (err instanceof HttpError && err.status === 404) return null;
    throw err;
  }
  return {
    agreementId: res.agreement_id,
    mmrRoot: hexToBytes(res.mmr_root),
    startSeq: BigInt(res.start_seq),
    leafCount: BigInt(res.leaf_count),
    providerSignature: soleProviderSignature(res),
  };
}

/** The commitment a {@link getMmrProof} proof is for. */
export type MmrProofCommitment = MmrCommitment;

/**
 * `GET /mmr_proof`: the MMR leaf at `leafIndex`, counted from
 * `commitment.startSeq`, in the MMR of `commitment`, and its inclusion proof.
 * Check the proof with `verifyMmrProof` against `commitment`. Reader-gated
 * like {@link getCommitment}: pass a member as `opts.signer` on a private
 * bucket.
 */
export async function getMmrProof(
  providerUrl: string,
  bucketId: bigint | number,
  commitment: MmrProofCommitment,
  leafIndex: bigint | number,
  opts: ProviderHttpOpts & { signer?: ChainSigner } = {},
): Promise<MmrProof> {
  const res = await providerFetch(providerUrl, "/mmr_proof", {
    params: {
      bucket_id: bucketId,
      leaf_index: leafIndex,
      mmr_root: toHex(commitment.mmrRoot),
      start_seq: commitment.startSeq,
      leaf_count: commitment.leafCount,
    },
    sign: opts.signer ? { signer: opts.signer.signer, bucketId } : undefined,
    retries: opts.retries ?? IDEMPOTENT_RETRIES,
    fetch: opts.fetch,
    signal: opts.signal,
  });
  if (!Array.isArray(res.items))
    throw new Error("Provider /mmr_proof response has no `items`: the provider node is older than this client");
  if (typeof res.leaf?.leaf_version !== "number")
    throw new Error("Provider /mmr_proof leaf has no `leaf_version`: the provider node is older than this client");
  return {
    leaf: {
      leafVersion: res.leaf.leaf_version,
      dataRoot: hexToBytes(res.leaf.data_root),
      dataSize: BigInt(res.leaf.data_size),
    },
    items: (res.items as string[]).map(hexToBytes),
  };
}

/** Thrown when a provider returns data that does not match the requested blob. */
export class BlobVerificationError extends Error {
  constructor(dataRoot: string, reason: string) {
    super(`Blob ${dataRoot} failed verification: ${reason}`);
    this.name = "BlobVerificationError";
  }
}

/** Thrown when a blob is larger than `ReadBlobOpts.maxSize`. */
export class BlobTooLargeError extends BlobVerificationError {
  constructor(dataRoot: string, reason: string) {
    super(dataRoot, reason);
    this.name = "BlobTooLargeError";
  }
}

export interface ReadBlobOpts extends ProviderHttpOpts {
  /**
   * The blob's size in bytes, when known. With a size, the chunks come from
   * `GET /read` with Merkle proofs; without one, from a `GET /node` walk of
   * the blob's tree. Both paths verify every chunk.
   */
  size?: bigint | number;
  /**
   * Largest blob in bytes to accept. The `GET /node` walk stops at a tree
   * deeper than a blob of this size needs and at chunks that add up to more
   * than this; a `size` above it fails before any request.
   */
  maxSize?: bigint | number;
}

/**
 * Read a whole blob by its CID and check it: every chunk must hash to its
 * place in the blob's Merkle tree with root `dataRoot`, and every
 * chunk except the last must be full. Throws {@link BlobVerificationError}
 * on a mismatch.
 */
export async function readBlob(
  providerUrl: string,
  bucketId: bigint,
  dataRoot: string | Uint8Array,
  opts: ReadBlobOpts = {},
): Promise<Uint8Array> {
  const root = typeof dataRoot === "string" ? hexToBytes(dataRoot) : dataRoot;
  if (opts.maxSize !== undefined && opts.size !== undefined && BigInt(opts.size) > BigInt(opts.maxSize)) {
    throw new BlobTooLargeError(toHex(root), `size ${opts.size} exceeds the limit of ${opts.maxSize} bytes`);
  }
  const chunks =
    opts.size === undefined
      ? await walkBlob(providerUrl, bucketId, root, opts)
      : await readBlobWithProofs(providerUrl, bucketId, root, opts.size, opts);
  const rootHex = toHex(root);
  chunks.forEach((c, i) => {
    const last = i === chunks.length - 1;
    if (last ? c.length > DEFAULT_CHUNK_SIZE : c.length !== DEFAULT_CHUNK_SIZE) {
      throw new BlobVerificationError(rootHex, `chunk ${i} has ${c.length} bytes`);
    }
  });
  return concatBytes(...chunks);
}

/** `GET /read` until all chunks arrive; each chunk is checked against its Merkle proof. */
async function readBlobWithProofs(
  providerUrl: string,
  bucketId: bigint,
  root: Uint8Array,
  size: bigint | number,
  opts: ProviderHttpOpts,
): Promise<Uint8Array[]> {
  const rootHex = toHex(root);
  const total = chunkCount(size);
  const out: Uint8Array[] = [];
  for (let start = 0; start < total; ) {
    const count = total - start;
    const res = await providerFetch(providerUrl, "/read", {
      params: {
        bucket_id: bucketId,
        data_root: rootHex,
        offset: BigInt(start) * BigInt(DEFAULT_CHUNK_SIZE),
        length: BigInt(count) * BigInt(DEFAULT_CHUNK_SIZE),
      },
      retries: opts.retries ?? IDEMPOTENT_RETRIES,
      fetch: opts.fetch,
      signal: opts.signal,
    });
    if (res.chunk_count !== total) {
      throw new BlobVerificationError(rootHex, `provider reports ${res.chunk_count} chunks, expected ${total}`);
    }
    if (res.start_chunk !== start) {
      throw new BlobVerificationError(rootHex, `provider started at chunk ${res.start_chunk}, expected ${start}`);
    }
    const got = res.chunks as { data: string; proof: string[] }[];
    if (got.length === 0 || got.length > count) {
      throw new BlobVerificationError(rootHex, `provider returned ${got.length} of ${count} chunks at ${start}`);
    }
    got.forEach((c, k) => {
      const data = base64ToBytes(c.data);
      const siblings = c.proof.map(hexToBytes);
      if (!verifyChunkProof(hashLeaf(data), start + k, siblings, root, total)) {
        throw new BlobVerificationError(rootHex, `chunk ${start + k} does not match its proof`);
      }
      out.push(data);
    });
    start += got.length;
  }
  const expected = BigInt(size);
  const actual = out.reduce((n, c) => n + BigInt(c.length), 0n);
  if (actual !== expected) {
    throw new BlobVerificationError(rootHex, `expected ${expected} bytes, got ${actual}`);
  }
  return out;
}

/**
 * Walk the blob's tree with `GET /node`. Every node must hash to its id (a
 * chunk as a leaf, an internal node over its two children), and the chunks
 * must rebuild `root`.
 */
async function walkBlob(providerUrl: string, bucketId: bigint, root: Uint8Array, opts: ReadBlobOpts): Promise<Uint8Array[]> {
  const rootHex = toHex(root);
  const limit = createLimiter(BLOB_CONCURRENCY);
  const maxSize = opts.maxSize === undefined ? undefined : BigInt(opts.maxSize);
  // A tree over n chunks has depth ceil(log2(n)).
  let maxDepth = Number.POSITIVE_INFINITY;
  if (maxSize !== undefined) {
    const maxChunks = chunkCount(maxSize);
    maxDepth = 0;
    while (2 ** maxDepth < maxChunks) maxDepth++;
  }
  let received = 0n;
  const walk = async (hash: Uint8Array, depth: number): Promise<Uint8Array[]> => {
    const hashHex = toHex(hash);
    if (depth > maxDepth) {
      throw new BlobTooLargeError(rootHex, `tree is deeper than a blob of ${maxSize} bytes`);
    }
    const body = await limit(() =>
      providerFetch(providerUrl, "/node", {
        params: { bucket_id: bucketId, hash: hashHex },
        retries: opts.retries ?? IDEMPOTENT_RETRIES,
        fetch: opts.fetch,
        signal: opts.signal,
      }),
    );
    const node = parseNode(body);
    if (!node || !bytesEq(nodeHash(node), hash)) {
      throw new BlobVerificationError(rootHex, `node ${hashHex} does not match its hash`);
    }
    if ("data" in node) {
      received += BigInt(node.data.length);
      if (maxSize !== undefined && received > maxSize) {
        throw new BlobTooLargeError(rootHex, `blob exceeds the limit of ${maxSize} bytes`);
      }
      return [node.data];
    }
    const parts = await Promise.all(node.children.map((c) => walk(c, depth + 1)));
    return parts.flat();
  };
  const chunks = await walk(root, 0);
  if (!bytesEq(merkleRoot(chunks.map(hashLeaf)), root)) {
    throw new BlobVerificationError(rootHex, "chunks do not rebuild the root");
  }
  return chunks;
}
