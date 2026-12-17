// SPDX-License-Identifier: Apache-2.0

import { afterEach, describe, expect, it, vi } from "vitest";
import { ecdsa, ed25519 } from "@polkadot-labs/hdkd-helpers";
import {
  bytesToBase64,
  CidMismatchError,
  computeCid,
  computeDataRoot,
  concatBytes,
  DEFAULT_CHUNK_SIZE,
  hashChildren,
  hashLeaf,
  hexToBytes,
  LEAF_VERSION,
  nodeHash,
  parseNode,
  toHex,
  verifyMmrProof,
} from "@web3-storage/core";

import { FakeProvider } from "./fake-provider.testing.js";
import {
  BaseSupersededError,
  BlobVerificationError,
  commitDataRoots,
  commitmentPayload,
  downloadChunk,
  downloadNode,
  fetchCheckpointSignature,
  getCommitment,
  getMmrProof,
  parseMultiSignature,
  putChunk,
  putInternalNode,
  readBlob,
  uploadBlob,
  uploadChunk,
  verifyProviderSignature,
  type ProviderCommit,
} from "./provider-http.js";
import { makeSigner, seedToKeypair, type ChainSigner } from "./signers.js";

const PROVIDER = "http://provider.test";
const BUCKET = 5n;
const signer = makeSigner("//Alice");

function blob(size: number): Uint8Array {
  return Uint8Array.from({ length: size }, (_, i) => (i * 31 + 7) % 251);
}

describe("uploadBlob / readBlob", () => {
  it.each([
    ["1 chunk", 1000, 1, 0],
    ["3 chunks", 2 * DEFAULT_CHUNK_SIZE + 5, 3, 2],
  ])("%s", async (_name, size, chunks, internalNodes) => {
    const provider = new FakeProvider();
    const bytes = blob(size);
    const r = await uploadBlob(PROVIDER, BUCKET, bytes, signer, { fetch: provider.fetch });
    expect(r.dataRoot).toBe(toHex(computeDataRoot(bytes)));
    expect(r.chunkHashes).toHaveLength(chunks);
    const puts = provider.calls.filter((c) => c.method === "PUT");
    // A node carries `data` (chunk) or `children` (internal node), never both.
    expect(puts.filter((c) => "data" in c.body && !("children" in c.body))).toHaveLength(chunks);
    expect(puts.filter((c) => "children" in c.body && !("data" in c.body))).toHaveLength(internalNodes);
    // The request has no hash, and the root is uploaded last.
    expect(puts.every((c) => !("hash" in c.body))).toBe(true);
    expect(toHex(nodeHash(parseNode(puts[puts.length - 1].body)!))).toBe(r.dataRoot);

    expect(await readBlob(PROVIDER, BUCKET, r.dataRoot, { fetch: provider.fetch })).toEqual(bytes);
    expect(await readBlob(PROVIDER, BUCKET, r.dataRoot, { fetch: provider.fetch, size })).toEqual(bytes);
  });

  it("uploads a repeated chunk once", async () => {
    const provider = new FakeProvider();
    await uploadBlob(PROVIDER, BUCKET, new Uint8Array(2 * DEFAULT_CHUNK_SIZE), signer, { fetch: provider.fetch });
    expect(provider.calls.filter((c) => c.method === "PUT" && "data" in c.body)).toHaveLength(1);
  });

  it("rejects empty data before any request", async () => {
    const provider = new FakeProvider();
    await expect(uploadBlob(PROVIDER, BUCKET, new Uint8Array(0), signer, { fetch: provider.fetch })).rejects.toThrow(
      /empty data has no chunk tree/,
    );
    expect(provider.calls).toEqual([]);
  });

  it("names the bucket on every read request", async () => {
    const provider = new FakeProvider();
    const bytes = blob(DEFAULT_CHUNK_SIZE + 1);
    const r = await uploadBlob(PROVIDER, BUCKET, bytes, signer, { fetch: provider.fetch });
    provider.calls.length = 0;
    await readBlob(PROVIDER, BUCKET, r.dataRoot, { fetch: provider.fetch });
    await readBlob(PROVIDER, BUCKET, r.dataRoot, { fetch: provider.fetch, size: bytes.length });
    const reads = provider.calls.filter((c) => c.method === "GET");
    expect(reads.map((c) => c.path)).toContain("/node");
    expect(reads.map((c) => c.path)).toContain("/read");
    expect(reads.every((c) => c.query.bucket_id === String(BUCKET))).toBe(true);
  });

  it("rejects tampered chunks on both read paths", async () => {
    const provider = new FakeProvider();
    const bytes = blob(DEFAULT_CHUNK_SIZE + 10);
    const r = await uploadBlob(PROVIDER, BUCKET, bytes, signer, { fetch: provider.fetch });
    provider.tamper(toHex(r.chunkHashes[1]), new Uint8Array(10));
    await expect(readBlob(PROVIDER, BUCKET, r.dataRoot, { fetch: provider.fetch })).rejects.toThrow(BlobVerificationError);
    await expect(readBlob(PROVIDER, BUCKET, r.dataRoot, { fetch: provider.fetch, size: bytes.length })).rejects.toThrow(
      /does not match its proof/,
    );
  });

  it("rejects a wrong chunk_count, start_chunk or empty page on the /read path", async () => {
    const provider = new FakeProvider();
    const bytes = blob(DEFAULT_CHUNK_SIZE + 10);
    const r = await uploadBlob(PROVIDER, BUCKET, bytes, signer, { fetch: provider.fetch });
    const rewrite = (edit: (body: { start_chunk: number; chunk_count: number; chunks: unknown[] }) => void) =>
      (async (input: RequestInfo | URL, init?: RequestInit) => {
        const res = await provider.fetch(input, init);
        if (!String(input).includes("/read?")) return res;
        const body = await res.json();
        edit(body);
        return new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });
      }) as typeof fetch;
    const read = (fetch: typeof globalThis.fetch) => readBlob(PROVIDER, BUCKET, r.dataRoot, { fetch, size: bytes.length });
    await expect(read(rewrite((b) => (b.chunk_count = 1)))).rejects.toThrow(/provider reports 1 chunks, expected 2/);
    await expect(read(rewrite((b) => (b.chunks = [])))).rejects.toThrow(/provider returned 0 of 2 chunks/);
    await expect(read(rewrite((b) => (b.start_chunk = 1)))).rejects.toThrow(
      /provider started at chunk 1, expected 0/,
    );
  });

  it("rejects a wrong size on the /read path", async () => {
    const provider = new FakeProvider();
    const bytes = blob(100);
    const r = await uploadBlob(PROVIDER, BUCKET, bytes, signer, { fetch: provider.fetch });
    await expect(readBlob(PROVIDER, BUCKET, r.dataRoot, { fetch: provider.fetch, size: 99 })).rejects.toThrow(/expected 99 bytes/);
  });

  it("enforces maxSize on both read paths", async () => {
    const provider = new FakeProvider();
    const small = blob(100);
    const s = await uploadBlob(PROVIDER, BUCKET, small, signer, { fetch: provider.fetch });
    expect(await readBlob(PROVIDER, BUCKET, s.dataRoot, { fetch: provider.fetch, maxSize: 100 })).toEqual(small);
    await expect(readBlob(PROVIDER, BUCKET, s.dataRoot, { fetch: provider.fetch, maxSize: 99 })).rejects.toThrow(
      /exceeds the limit of 99 bytes/,
    );
    await expect(readBlob(PROVIDER, BUCKET, s.dataRoot, { fetch: provider.fetch, size: 100, maxSize: 99 })).rejects.toThrow(
      /exceeds the limit/,
    );

    // Three chunks need depth 2; a one-chunk limit allows depth 0.
    const big = blob(2 * DEFAULT_CHUNK_SIZE + 5);
    const b = await uploadBlob(PROVIDER, BUCKET, big, signer, { fetch: provider.fetch });
    await expect(readBlob(PROVIDER, BUCKET, b.dataRoot, { fetch: provider.fetch, maxSize: DEFAULT_CHUNK_SIZE })).rejects.toThrow(
      /deeper than a blob/,
    );
    expect(await readBlob(PROVIDER, BUCKET, b.dataRoot, { fetch: provider.fetch, maxSize: big.length })).toEqual(big);
  });
});

describe("commitDataRoots / getCommitment / getMmrProof", () => {
  it("returns null for a bucket the provider has no data for", async () => {
    const provider = new FakeProvider();
    expect(await getCommitment(PROVIDER, BUCKET, 0, { fetch: provider.fetch, signer })).toBeNull();
  });

  it("throws no_agreement once the provider's agreement on the bucket ended", async () => {
    const provider = new FakeProvider();
    const r = await uploadBlob(PROVIDER, BUCKET, blob(1), signer, { fetch: provider.fetch });
    await commitDataRoots(PROVIDER, BUCKET, [r], signer, provider.agreement, { fetch: provider.fetch });
    provider.endAgreement(BUCKET);
    await expect(getCommitment(PROVIDER, BUCKET, 0, { fetch: provider.fetch, signer })).rejects.toMatchObject({
      status: 403,
      message: expect.stringContaining("no_agreement"),
    });
  });

  it("throws unknown_agreement for an agreement id that is not the provider's", async () => {
    const provider = new FakeProvider();
    const r = await uploadBlob(PROVIDER, BUCKET, blob(1), signer, { fetch: provider.fetch });
    const other = { ...provider.agreement, agreementId: 9 };
    for (const request of [
      getCommitment(PROVIDER, BUCKET, 9, { fetch: provider.fetch, signer }),
      commitDataRoots(PROVIDER, BUCKET, [r], signer, other, { fetch: provider.fetch }),
    ]) {
      await expect(request).rejects.toMatchObject({ status: 400, message: expect.stringContaining("unknown_agreement") });
    }
    expect(provider.committed(BUCKET)).toEqual([]);
  });

  it("commits roots in order and proves the last leaf", async () => {
    const provider = new FakeProvider();
    const uploads = [];
    for (const size of [1, 2, 3]) {
      uploads.push(await uploadBlob(PROVIDER, BUCKET, blob(size), signer, { fetch: provider.fetch }));
    }
    const roots = uploads.map((u) => u.dataRoot);
    const commit = await commitDataRoots(PROVIDER, BUCKET, uploads, signer, provider.agreement, { fetch: provider.fetch });
    expect(commit.leafIndices).toEqual([0n, 1n, 2n]);
    expect(provider.committed(BUCKET)).toEqual(roots);

    // The client computed the commitment the provider serves.
    const commitment = (await getCommitment(PROVIDER, BUCKET, 0, { fetch: provider.fetch, signer }))!;
    expect(commitment.leafCount).toBe(3n);
    expect(commit.leafCount).toBe(3n);
    expect(toHex(commitment.mmrRoot)).toBe(commit.mmrRoot);
    expect(commitment.providerSignature).toMatch(/^0x01/);
    // A later commit does not change the proofs for this commitment.
    const later = await uploadBlob(PROVIDER, BUCKET, blob(4), signer, { fetch: provider.fetch });
    const second = await commitDataRoots(PROVIDER, BUCKET, [later], signer, provider.agreement, { fetch: provider.fetch });
    expect(second.leafIndices).toEqual([3n]);
    for (const index of [0n, 1n, 2n]) {
      const proof = await getMmrProof(PROVIDER, BUCKET, commitment, index, { fetch: provider.fetch, signer });
      expect(proof.leaf.leafVersion).toBe(LEAF_VERSION);
      expect(toHex(proof.leaf.dataRoot)).toBe(roots[Number(index)]);
      expect(verifyMmrProof(proof, index, commitment.mmrRoot, commitment.leafCount)).toBe(true);
    }
  });

  it("throws when the provider's signature does not verify with the registered key", async () => {
    const provider = new FakeProvider();
    const r = await uploadBlob(PROVIDER, BUCKET, blob(1), signer, { fetch: provider.fetch });
    provider.keypair = seedToKeypair("//Eve");
    await expect(
      commitDataRoots(PROVIDER, BUCKET, [r], signer, provider.agreement, { fetch: provider.fetch }),
    ).rejects.toThrow(/does not verify/);
  });

  it("throws after the provider committed when the agreement's chain check throws", async () => {
    const provider = new FakeProvider();
    const r = await uploadBlob(PROVIDER, BUCKET, blob(1), signer, { fetch: provider.fetch });
    const checked: ProviderCommit[] = [];
    const agreement = {
      ...provider.agreement,
      async checkCommit(commit: ProviderCommit) {
        checked.push(commit);
        throw new Error("void commitment");
      },
    };
    await expect(
      commitDataRoots(PROVIDER, BUCKET, [r], signer, agreement, { fetch: provider.fetch }),
    ).rejects.toThrow(/void commitment/);
    expect(checked).toMatchObject([{ agreement_id: 0, start_seq: 0, leaf_count: 1 }]);
    expect(provider.committed(BUCKET)).toEqual([r.dataRoot]);
  });

  it("throws when the committed size is not the stored size", async () => {
    const provider = new FakeProvider();
    const r = await uploadBlob(PROVIDER, BUCKET, blob(3), signer, { fetch: provider.fetch });
    // The provider signs the leaf with the stored size, the client computes another commitment.
    await expect(
      commitDataRoots(PROVIDER, BUCKET, [{ dataRoot: r.dataRoot, size: 4 }], signer, provider.agreement, {
        fetch: provider.fetch,
      }),
    ).rejects.toThrow(/does not verify/);
  });

  it("commits on the new base after the provider answers unknown_base", async () => {
    const provider = new FakeProvider();
    const r = await uploadBlob(PROVIDER, BUCKET, blob(1), signer, { fetch: provider.fetch });
    let commits = 0;
    const racing = (async (input: RequestInfo | URL, init?: RequestInit) => {
      if (String(input).endsWith("/commit") && commits++ === 0) {
        return new Response(JSON.stringify({ error: "unknown_base" }), { status: 400 });
      }
      return provider.fetch(input, init);
    }) as typeof fetch;
    const commit = await commitDataRoots(PROVIDER, BUCKET, [r], signer, provider.agreement, { fetch: racing });
    expect(commits).toBe(2);
    expect(commit.leafIndices).toEqual([0n]);
    expect(provider.committed(BUCKET)).toEqual([r.dataRoot]);
  });

  it("throws after three commits that the provider answers with unknown_base", async () => {
    const provider = new FakeProvider();
    const r = await uploadBlob(PROVIDER, BUCKET, blob(1), signer, { fetch: provider.fetch });
    let commits = 0;
    const racing = (async (input: RequestInfo | URL, init?: RequestInit) => {
      if (!String(input).endsWith("/commit")) return provider.fetch(input, init);
      commits++;
      return new Response(JSON.stringify({ error: "unknown_base" }), { status: 400 });
    }) as typeof fetch;
    await expect(
      commitDataRoots(PROVIDER, BUCKET, [r], signer, provider.agreement, { fetch: racing }),
    ).rejects.toThrow(/No commit for bucket/);
    expect(commits).toBe(3);
    expect(provider.committed(BUCKET)).toEqual([]);
  });

  it("commits on the snapshot after the provider answers base_superseded", async () => {
    const provider = new FakeProvider();
    const [a, b, c] = await Promise.all(
      [blob(1), blob(2), blob(3)].map((x) => uploadBlob(PROVIDER, BUCKET, x, signer, { fetch: provider.fetch })),
    );
    const first = await commitDataRoots(PROVIDER, BUCKET, [a], signer, provider.agreement, { fetch: provider.fetch });
    await commitDataRoots(PROVIDER, BUCKET, [b], signer, provider.agreement, { fetch: provider.fetch });
    const snapshot = { mmrRoot: hexToBytes(first.mmrRoot), startSeq: 0n, leafCount: 1n };
    const peakQueries: Record<string, string>[] = [];
    let commits = 0;
    const superseded = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = new URL(String(input));
      if (url.pathname === "/mmr_peaks") peakQueries.push(Object.fromEntries(url.searchParams));
      if (url.pathname === "/commit" && commits++ === 0) {
        return new Response(JSON.stringify({ error: "base_superseded" }), { status: 409 });
      }
      return provider.fetch(input, init);
    }) as typeof fetch;
    const agreement = { ...provider.agreement, snapshot: async () => snapshot };
    const commit = await commitDataRoots(PROVIDER, BUCKET, [c], signer, agreement, { fetch: superseded });
    expect(commits).toBe(2);
    expect(commit.leafIndices).toEqual([1n]);
    expect(peakQueries[1]).toMatchObject({ mmr_root: first.mmrRoot, start_seq: "0", leaf_count: "1" });
    expect(provider.committed(BUCKET)).toEqual([a.dataRoot, c.dataRoot]);
  });

  it("commits on the snapshot when the chain check reports that the commitment does not contain it", async () => {
    const provider = new FakeProvider();
    const [a, b, c] = await Promise.all(
      [blob(1), blob(2), blob(3)].map((x) => uploadBlob(PROVIDER, BUCKET, x, signer, { fetch: provider.fetch })),
    );
    const first = await commitDataRoots(PROVIDER, BUCKET, [a], signer, provider.agreement, { fetch: provider.fetch });
    await commitDataRoots(PROVIDER, BUCKET, [b], signer, provider.agreement, { fetch: provider.fetch });
    const snapshot = { mmrRoot: hexToBytes(first.mmrRoot), startSeq: 0n, leafCount: 1n };
    const checked: ProviderCommit[] = [];
    const agreement = {
      ...provider.agreement,
      async checkCommit(commit: ProviderCommit) {
        checked.push(commit);
        if (checked.length === 1) throw new BaseSupersededError(snapshot, "void commitment");
      },
    };
    const commit = await commitDataRoots(PROVIDER, BUCKET, [c], signer, agreement, { fetch: provider.fetch });
    expect(checked).toMatchObject([{ leaf_count: 3 }, { leaf_count: 2 }]);
    expect(commit.leafIndices).toEqual([1n]);
    expect(provider.committed(BUCKET)).toEqual([a.dataRoot, c.dataRoot]);
  });

  it("throws without a commit request when the peaks do not match the provider's commitment", async () => {
    const provider = new FakeProvider();
    const [first, second] = await Promise.all(
      [blob(1), blob(2)].map((b) => uploadBlob(PROVIDER, BUCKET, b, signer, { fetch: provider.fetch })),
    );
    await commitDataRoots(PROVIDER, BUCKET, [first], signer, provider.agreement, { fetch: provider.fetch });
    const requests: string[] = [];
    const wrongPeaks = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const path = new URL(String(input)).pathname;
      requests.push(path);
      if (path === "/mmr_peaks") return new Response(JSON.stringify({ peaks: [] }));
      return provider.fetch(input, init);
    }) as typeof fetch;
    await expect(
      commitDataRoots(PROVIDER, BUCKET, [second], signer, provider.agreement, { fetch: wrongPeaks }),
    ).rejects.toThrow(/No commit for bucket/);
    expect(requests.filter((path) => path === "/mmr_peaks")).toHaveLength(3);
    expect(requests).not.toContain("/commit");
    expect(provider.committed(BUCKET)).toEqual([first.dataRoot]);
  });

  it("signs the gated reads when given a signer; the provider rejects them unsigned", async () => {
    const provider = new FakeProvider();
    const r = await uploadBlob(PROVIDER, BUCKET, blob(1), signer, { fetch: provider.fetch });
    await commitDataRoots(PROVIDER, BUCKET, [r], signer, provider.agreement, { fetch: provider.fetch });
    await expect(getCommitment(PROVIDER, BUCKET, 0, { fetch: provider.fetch })).rejects.toMatchObject({ status: 401 });
    const commitment = (await getCommitment(PROVIDER, BUCKET, 0, { fetch: provider.fetch, signer }))!;
    await expect(getMmrProof(PROVIDER, BUCKET, commitment, 0, { fetch: provider.fetch })).rejects.toMatchObject({
      status: 401,
    });
    expect((await getMmrProof(PROVIDER, BUCKET, commitment, 0, { fetch: provider.fetch, signer })).items).toEqual([]);
  });

  it("sends the commitment parameters", async () => {
    const fetchMock = stubFetch(() => ({
      leaf: { leaf_version: LEAF_VERSION, data_root: toHex(new Uint8Array(32)), data_size: 1 },
      items: [],
    }));
    const mmrRoot = new Uint8Array(32).fill(7);
    await getMmrProof(PROVIDER, BUCKET, { mmrRoot, startSeq: 2n, leafCount: 9n }, 3);
    const url = new URL(fetchMock.mock.calls[0][0]);
    expect(url.searchParams.get("bucket_id")).toBe("5");
    expect(url.searchParams.get("leaf_index")).toBe("3");
    expect(url.searchParams.get("mmr_root")).toBe(toHex(mmrRoot));
    expect(url.searchParams.get("start_seq")).toBe("2");
    expect(url.searchParams.get("leaf_count")).toBe("9");
  });

  it("rejects an /mmr_proof leaf without leaf_version", async () => {
    stubFetch(() => ({ leaf: { data_root: toHex(new Uint8Array(32)), data_size: 1 }, items: [] }));
    const commitment = { mmrRoot: new Uint8Array(32), startSeq: 0n, leafCount: 1n };
    await expect(getMmrProof(PROVIDER, BUCKET, commitment, 0)).rejects.toThrow(/no `leaf_version`/);
  });

  it("signs writes", async () => {
    const provider = new FakeProvider();
    await uploadBlob(PROVIDER, BUCKET, blob(1), signer, { fetch: provider.fetch });
    const root = toHex(computeCid(blob(1)));
    await commitDataRoots(PROVIDER, BUCKET, [{ dataRoot: root, size: 1 }], signer, provider.agreement, {
      fetch: provider.fetch,
    });
    // The fake rejects unsigned writes and gated reads with 401; every call succeeded. The empty MMR has no peaks to read.
    expect(provider.calls.map((c) => `${c.method} ${c.path}`)).toEqual(["PUT /node", "GET /commitment", "POST /commit"]);
    const commit = provider.calls[2].body;
    expect(commit).toMatchObject({ agreement_id: 0, leaf_version: LEAF_VERSION, data_roots: [root] });
    expect(commit.base).toEqual({ mmr_root: toHex(new Uint8Array(32)), start_seq: 0, leaf_count: 0 });
  });
});

describe("commitmentPayload / verifyProviderSignature", () => {
  // The vector of `commitment_payload_encoding_is_byte_identical` in crates/primitives/storage.
  const agreement = {
    agreementId: 7,
    genesisHash: new Uint8Array(32).fill(0xaa),
    providerPublicKey: new Uint8Array(32),
    checkCommit: async () => {},
    snapshot: async () => ({ mmrRoot: new Uint8Array(32), startSeq: 0n, leafCount: 0n }),
  };
  const payload = commitmentPayload(agreement, 1n, { mmrRoot: new Uint8Array(32), startSeq: 10n, leafCount: 5n });

  it("encodes the SCALE CommitmentPayload", () => {
    expect(toHex(payload)).toBe(
      "0x02" + "aa".repeat(32) + "0100000000000000" + "07000000" + "00".repeat(32) + "0a00000000000000" + "0500000000000000",
    );
  });

  const keypair = (curve: typeof ed25519, fill: number) => {
    const privateKey = new Uint8Array(32).fill(fill);
    return { publicKey: curve.getPublicKey(privateKey), sign: (message: Uint8Array) => curve.sign(message, privateKey) };
  };

  it.each([
    ["Ed25519", 0, keypair(ed25519, 1), keypair(ed25519, 9)],
    ["Sr25519", 1, seedToKeypair("//Alice"), seedToKeypair("//Bob")],
    ["Ecdsa", 2, keypair(ecdsa, 3), keypair(ecdsa, 9)],
  ] as const)("verifies an %s signature with the registered key only", (_name, variant, key, other) => {
    const signature = toHex(new Uint8Array([variant, ...key.sign(payload)]));
    expect(verifyProviderSignature(key.publicKey, signature, payload)).toBe(true);
    expect(verifyProviderSignature(key.publicKey, signature, payload.subarray(1))).toBe(false);
    expect(verifyProviderSignature(other.publicKey, signature, payload)).toBe(false);
  });

  // The vector of `eth_signature_is_the_vector_of_the_typescript_test` in clients/storage.
  it("verifies an Eth signature that the Rust side produced", () => {
    const publicKey = hexToBytes("0x03462779ad4aad39514614751a71085f2f10e1c7a593e4e030efb5b8721ce55b0b");
    const signature =
      "0x03a774dfd6d82dc2932949b6e01aef0d5c084d00e24db2da7a1f2428a29b3d6d6829831437cf8cd428b0368ac4baa05236f52e68c7fb079e45bbde0fd09d4ddac700";
    const message = new TextEncoder().encode("commitment payload");
    expect(verifyProviderSignature(publicKey, signature, message)).toBe(true);
    expect(verifyProviderSignature(publicKey, signature, message.subarray(1))).toBe(false);
    expect(verifyProviderSignature(keypair(ecdsa, 9).publicKey, signature, message)).toBe(false);
    // The same bytes under the `Ecdsa` variant: blake2b-256 instead of keccak-256.
    expect(verifyProviderSignature(publicKey, "0x02" + signature.slice(4), message)).toBe(false);
  });

  it("parseMultiSignature throws for an empty signature, an unknown variant and a wrong length", () => {
    expect(() => parseMultiSignature("0x")).toThrow("signature too short to contain a MultiSignature variant byte");
    expect(() => parseMultiSignature("0x09" + "00".repeat(64))).toThrow("unknown MultiSignature variant byte: 9");
    expect(() => parseMultiSignature("0x01" + "00".repeat(63))).toThrow("Sr25519 signature must be 64 bytes, got 63");
    expect(parseMultiSignature("0x03" + "07".repeat(65))).toEqual({ scheme: "Eth", signature: new Uint8Array(65).fill(7) });
  });

  it("returns false for a malformed signature", () => {
    const publicKey = new Uint8Array(32).fill(1);
    expect(verifyProviderSignature(publicKey, "0x", payload)).toBe(false);
    expect(verifyProviderSignature(publicKey, "0x01", payload)).toBe(false);
    expect(verifyProviderSignature(publicKey, "0x09" + "00".repeat(64), payload)).toBe(false);
    expect(verifyProviderSignature(publicKey, "0x03" + "00".repeat(65), payload)).toBe(false);
  });
});

describe("FakeProvider", () => {
  const auth = { Authorization: "Web3Storage test" };
  const put = (provider: FakeProvider, body: unknown) =>
    provider.fetch(`${PROVIDER}/node`, { method: "PUT", headers: auth, body: JSON.stringify(body) });

  it("rejects a node with both data and children", async () => {
    const provider = new FakeProvider();
    const left = hashLeaf(new Uint8Array([1]));
    const right = hashLeaf(new Uint8Array([2]));
    for (const i of [1, 2]) {
      await put(provider, { bucket_id: 5, data: bytesToBase64(new Uint8Array([i])) });
    }
    const res = await put(provider, {
      bucket_id: 5,
      data: bytesToBase64(concatBytes(left, right)),
      children: [toHex(left), toHex(right)],
    });
    expect(res.status).toBe(400);
  });

  it("requires bucket_id on GET /node and GET /read", async () => {
    const provider = new FakeProvider();
    const r = await uploadBlob(PROVIDER, BUCKET, blob(10), signer, { fetch: provider.fetch });
    const get = async (path: string, query: string) => (await provider.fetch(`${PROVIDER}${path}?${query}`)).status;
    expect(await get("/node", `hash=${r.dataRoot}`)).toBe(400);
    expect(await get("/read", `data_root=${r.dataRoot}&offset=0&length=10`)).toBe(400);
    expect(await get("/node", `bucket_id=99&hash=${r.dataRoot}`)).toBe(404);
    expect(await get("/node", `bucket_id=${BUCKET}&hash=${r.dataRoot}`)).toBe(200);
  });

  it("rejects an empty chunk and a node over chunks below the chunk size", async () => {
    const provider = new FakeProvider();
    const empty = await put(provider, { bucket_id: 5, data: "" });
    expect([empty.status, (await empty.json()).error]).toEqual([400, "empty_chunk"]);

    const children = [];
    for (const i of [1, 2]) {
      const chunk = new Uint8Array([i]);
      expect((await put(provider, { bucket_id: 5, data: bytesToBase64(chunk) })).status).toBe(200);
      children.push(toHex(hashLeaf(chunk)));
    }
    const node = await put(provider, { bucket_id: 5, children });
    expect([node.status, (await node.json()).error]).toEqual([400, "non_canonical_node"]);
  });

  it("lists every root of a commit that is not stored", async () => {
    const provider = new FakeProvider();
    const stored = await uploadBlob(PROVIDER, BUCKET, blob(1), signer, { fetch: provider.fetch });
    const missing = [toHex(new Uint8Array(32).fill(1)), toHex(new Uint8Array(32).fill(2))];
    const leaves = [stored, ...missing.map((dataRoot) => ({ dataRoot, size: 1 }))];
    await expect(
      commitDataRoots(PROVIDER, BUCKET, leaves, signer, provider.agreement, { fetch: provider.fetch }),
    ).rejects.toMatchObject({ status: 400, message: expect.stringMatching(/root_not_found.*missing/) });
    expect(provider.committed(BUCKET)).toEqual([]);
  });
});

const enc = new TextEncoder();

function jsonResponse(body: unknown): Response {
  return new Response(JSON.stringify(body), { status: 200 });
}

function stubFetch(handler: (url: URL, init?: RequestInit) => unknown) {
  const fetchMock = vi.fn(async (url: URL | string, init?: RequestInit) =>
    jsonResponse(handler(new URL(url), init)),
  );
  vi.stubGlobal("fetch", fetchMock);
  return fetchMock;
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("fetchCheckpointSignature", () => {
  // An MMR of two leaves: the snapshot is its first leaf, whose hash is its
  // only peak and its root. The proof's one item is the second leaf's hash.
  const first = new Uint8Array(32).fill(1);
  const second = new Uint8Array(32).fill(2);
  const snapshot = { mmrRoot: first, startSeq: 0n, leafCount: 1n };
  const response = (items: Uint8Array[]) => ({
    agreement_id: 0,
    mmr_root: toHex(hashChildren(first, second)),
    start_seq: 0,
    leaf_count: 2,
    provider_signatures: [{ signer: "5Provider", signature: "0x01" }],
    consistency_proof: { prev_peaks: [toHex(first)], items: items.map(toHex) },
  });

  it("sends the snapshot and returns the proof from it, verified", async () => {
    const fetchMock = stubFetch(() => response([second]));
    const commit = await fetchCheckpointSignature("http://provider", 1n, 0, undefined, snapshot);
    const url = new URL(fetchMock.mock.calls[0][0] as string);
    expect(url.searchParams.get("prev_start_seq")).toBe("0");
    expect(url.searchParams.get("prev_leaf_count")).toBe("1");
    expect(commit.consistency_proof).toEqual({ prev_peaks: [toHex(first)], items: [toHex(second)] });
  });

  it("rejects a proof that does not verify against the snapshot", async () => {
    stubFetch(() => response([first]));
    await expect(fetchCheckpointSignature("http://provider", 1n, 0, undefined, snapshot)).rejects.toThrow(
      /does not verify against the snapshot/,
    );
  });

  it("returns no proof without a snapshot", async () => {
    const fetchMock = stubFetch(() => response([second]));
    const commit = await fetchCheckpointSignature("http://provider", 1n, 0);
    expect(new URL(fetchMock.mock.calls[0][0] as string).searchParams.has("prev_start_seq")).toBe(false);
    expect(commit.consistency_proof).toBeUndefined();
  });
});

describe("downloadChunk", () => {
  it("returns a chunk that hashes as a leaf", async () => {
    const chunk = enc.encode("a chunk");
    stubFetch(() => ({ data: bytesToBase64(chunk), children: null }));
    await expect(downloadChunk(PROVIDER, 1n, toHex(hashLeaf(chunk)))).resolves.toEqual(chunk);
  });

  it("names the bucket in the request, which the provider requires", async () => {
    const chunk = enc.encode("a chunk");
    const fetchMock = stubFetch(() => ({ data: bytesToBase64(chunk), children: null }));
    await downloadChunk(PROVIDER, 7n, toHex(hashLeaf(chunk)));
    const url = new URL(fetchMock.mock.calls[0][0]);
    expect(url.searchParams.get("bucket_id")).toBe("7");
    expect(url.searchParams.get("hash")).toBe(toHex(hashLeaf(chunk)));
  });

  it("throws for an internal node", async () => {
    const left = hashLeaf(enc.encode("left"));
    const right = hashLeaf(enc.encode("right"));
    stubFetch(() => ({ children: [toHex(left), toHex(right)] }));
    await expect(downloadChunk(PROVIDER, 1n, toHex(hashChildren(left, right)))).rejects.toThrow(
      "is an internal node, not a chunk",
    );
  });

  it("throws CidMismatchError for tampered chunk bytes", async () => {
    const chunk = enc.encode("a chunk");
    stubFetch(() => ({ data: bytesToBase64(enc.encode("another")), children: null }));
    await expect(downloadChunk(PROVIDER, 1n, toHex(hashLeaf(chunk)))).rejects.toBeInstanceOf(
      CidMismatchError,
    );
  });

  it("throws CidMismatchError when a node has both data and children", async () => {
    const left = hashLeaf(enc.encode("left"));
    const right = hashLeaf(enc.encode("right"));
    stubFetch(() => ({
      data: bytesToBase64(concatBytes(left, right)),
      children: [toHex(left), toHex(right)],
    }));
    await expect(downloadChunk(PROVIDER, 1n, toHex(hashChildren(left, right)))).rejects.toBeInstanceOf(
      CidMismatchError,
    );
  });

  it("throws CidMismatchError when a node does not have exactly two children", async () => {
    const left = hashLeaf(enc.encode("left"));
    stubFetch(() => ({ children: [toHex(left)] }));
    await expect(downloadChunk(PROVIDER, 1n, toHex(hashLeaf(left)))).rejects.toBeInstanceOf(CidMismatchError);
  });

  it("does not accept a node's bytes served as a chunk", async () => {
    const left = hashLeaf(enc.encode("left"));
    const right = hashLeaf(enc.encode("right"));
    const data = new Uint8Array([...left, ...right]);
    stubFetch(() => ({ data: bytesToBase64(data), children: null }));
    await expect(downloadChunk(PROVIDER, 1n, toHex(hashChildren(left, right)))).rejects.toBeInstanceOf(
      CidMismatchError,
    );
  });
});

describe("downloadNode", () => {
  it("returns a chunk's bytes", async () => {
    const chunk = enc.encode("a chunk");
    stubFetch(() => ({ data: bytesToBase64(chunk) }));
    await expect(downloadNode(PROVIDER, 1n, toHex(hashLeaf(chunk)))).resolves.toEqual({ data: chunk });
  });

  it("returns an internal node's two child hashes", async () => {
    const left = hashLeaf(enc.encode("left"));
    const right = hashLeaf(enc.encode("right"));
    stubFetch(() => ({ children: [toHex(left), toHex(right)] }));
    await expect(downloadNode(PROVIDER, 1n, toHex(hashChildren(left, right)))).resolves.toEqual({
      children: [left, right],
    });
  });

  it("throws CidMismatchError for children that do not hash to the requested hash", async () => {
    const left = hashLeaf(enc.encode("left"));
    const right = hashLeaf(enc.encode("right"));
    stubFetch(() => ({ children: [toHex(right), toHex(left)] }));
    await expect(downloadNode(PROVIDER, 1n, toHex(hashChildren(left, right)))).rejects.toBeInstanceOf(
      CidMismatchError,
    );
  });
});

describe("chunk uploads", () => {
  const signer = {
    signer: { publicKey: new Uint8Array(32), signBytes: async () => new Uint8Array(64) },
  } as unknown as ChainSigner;

  /** A provider that answers `PUT /node` with the hash of the node it received. */
  const stubNodeStore = () =>
    stubFetch((_url, init) => ({ hash: toHex(nodeHash(parseNode(JSON.parse(init?.body as string))!)) }));

  it("putChunk sends the bytes without a hash and returns the leaf hash", async () => {
    const fetchMock = stubNodeStore();
    const result = await putChunk(PROVIDER, 1n, "payload", signer);
    expect(result.hash).toBe(toHex(hashLeaf(enc.encode("payload"))));
    const body = JSON.parse(fetchMock.mock.calls[0][1]?.body as string);
    expect(body.hash).toBeUndefined();
    expect(body.data).toBe(bytesToBase64(enc.encode("payload")));
    expect(body.children).toBeUndefined();
  });

  it("putInternalNode sends the child hashes without a hash and returns the node hash", async () => {
    const fetchMock = stubNodeStore();
    const left = hashLeaf(enc.encode("left"));
    const right = hashLeaf(enc.encode("right"));
    const result = await putInternalNode(PROVIDER, 1n, left, right, signer);
    expect(result.hash).toBe(toHex(hashChildren(left, right)));
    const body = JSON.parse(fetchMock.mock.calls[0][1]?.body as string);
    expect(body.hash).toBeUndefined();
    expect(body.children).toEqual([toHex(left), toHex(right)]);
    expect(body.data).toBeUndefined();
  });

  it("putChunk throws CidMismatchError when the provider returns another hash", async () => {
    stubFetch(() => ({ hash: toHex(new Uint8Array(32)) }));
    await expect(putChunk(PROVIDER, 1n, "payload", signer)).rejects.toBeInstanceOf(CidMismatchError);
    stubFetch(() => ({}));
    await expect(putChunk(PROVIDER, 1n, "payload", signer)).rejects.toBeInstanceOf(CidMismatchError);
  });

  it("uploadChunk commits the chunk as one leaf and returns the verified commitment", async () => {
    const provider = new FakeProvider();
    vi.stubGlobal("fetch", provider.fetch);
    const result = await uploadChunk(PROVIDER, 1n, "payload", signer, provider.agreement);
    const expected = toHex(hashLeaf(enc.encode("payload")));
    expect(result.hash).toBe(expected);
    expect(provider.committed(1n)).toEqual([expected]);
    expect(result.commit).toMatchObject({ agreement_id: 0, start_seq: 0, leaf_count: 1, leaf_indices: [0] });
    const commitment = (await getCommitment(PROVIDER, 1n, 0, { signer }))!;
    expect(result.commit.mmr_root).toBe(toHex(commitment.mmrRoot));
    const payload = commitmentPayload(provider.agreement, 1n, commitment);
    expect(
      verifyProviderSignature(provider.agreement.providerPublicKey, result.commit.provider_signature, payload),
    ).toBe(true);
  });

  it("putChunk and uploadChunk throw for a leaf above DEFAULT_CHUNK_SIZE without a request", async () => {
    const fetchMock = stubFetch(() => ({}));
    const oversized = new Uint8Array(DEFAULT_CHUNK_SIZE + 1);
    await expect(putChunk(PROVIDER, 1n, oversized, signer)).rejects.toThrow(RangeError);
    await expect(uploadChunk(PROVIDER, 1n, oversized, signer, new FakeProvider().agreement)).rejects.toThrow(RangeError);
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("putChunk and uploadChunk accept a leaf of DEFAULT_CHUNK_SIZE", async () => {
    const provider = new FakeProvider();
    vi.stubGlobal("fetch", provider.fetch);
    const leaf = new Uint8Array(DEFAULT_CHUNK_SIZE);
    await putChunk(PROVIDER, 1n, leaf, signer);
    await uploadChunk(PROVIDER, 1n, leaf, signer, provider.agreement);
    expect(provider.committed(1n)).toEqual([toHex(hashLeaf(leaf))]);
  });
});
