// SPDX-License-Identifier: Apache-2.0

import { afterEach, describe, expect, it, vi } from "vitest";

import { hashChildren, toHex } from "@web3-storage/core";
import type { ParachainApi } from "../address.js";
import { BaseSupersededError, type ProviderCommit } from "../provider-http.js";
import { makeSigner } from "../signers.js";
import { checkCommit, checkpointConsistencyProof, getSnapshot } from "./storage-provider.js";

const PROVIDER = "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY";

/** Chain state for `checkCommit`: the provider's agreement, the anchor block and the bucket's snapshot. */
function chain(state: {
  agreement?: { agreement_id: number; expires_at: number };
  now: number;
  snapshot?: { mmr_root?: string; start_seq: bigint; leaf_count: bigint };
}): ParachainApi {
  return {
    apis: { StorageProviderApi: { current_anchor_block: async () => state.now } },
    query: {
      StorageProvider: {
        StorageAgreements: { getValue: async () => state.agreement },
        Buckets: { getValue: async () => ({ snapshot: state.snapshot && { commitment: state.snapshot } }) },
      },
    },
  } as unknown as ParachainApi;
}

function commit(startSeq: number, leafCount: number): ProviderCommit {
  return { agreement_id: 7, mmr_root: "0x", start_seq: startSeq, leaf_count: leafCount, provider_signature: "0x" };
}

describe("checkCommit", () => {
  const agreement = { agreement_id: 7, expires_at: 100 };

  it("accepts a commitment under an unexpired agreement that contains the snapshot", async () => {
    await checkCommit(chain({ agreement, now: 99 }), 1n, PROVIDER, commit(0, 0));
    const snapshot = { start_seq: 5n, leaf_count: 10n };
    await checkCommit(chain({ agreement, now: 99, snapshot }), 1n, PROVIDER, commit(5, 10));
    await checkCommit(chain({ agreement, now: 99, snapshot }), 1n, PROVIDER, commit(5, 11));
  });

  it("rejects a commitment under an expired, replaced or missing agreement", async () => {
    const check = (state: Parameters<typeof chain>[0]) => checkCommit(chain(state), 1n, PROVIDER, commit(0, 1));
    await expect(check({ agreement, now: 100 })).rejects.toThrow(/expired at anchor block 100/);
    await expect(check({ agreement: { agreement_id: 8, expires_at: 100 }, now: 99 })).rejects.toThrow(/no agreement 7/);
    await expect(check({ now: 99 })).rejects.toThrow(/no agreement 7/);
  });

  it("rejects a commitment that does not contain the on-chain snapshot with the snapshot", async () => {
    const snapshot = { mmr_root: "0x" + "07".repeat(32), start_seq: 5n, leaf_count: 10n };
    const check = (c: ProviderCommit, s?: typeof snapshot) => checkCommit(chain({ agreement, now: 0, snapshot: s }), 1n, PROVIDER, c);
    for (const rejected of [check(commit(5, 9), snapshot), check(commit(4, 11), snapshot)]) {
      const err = await rejected.catch((e: unknown) => e);
      expect(err).toBeInstanceOf(BaseSupersededError);
      expect(err).toMatchObject({ snapshot: { mmrRoot: new Uint8Array(32).fill(7), startSeq: 5n, leafCount: 10n } });
    }
    await expect(check(commit(1, 3))).rejects.toMatchObject({
      message: expect.stringMatching(/does not contain the on-chain snapshot/),
      snapshot: { mmrRoot: new Uint8Array(32), startSeq: 0n, leafCount: 0n },
    });
  });
});

describe("getSnapshot", () => {
  it("reads the bucket's snapshot, or the empty MMR at start_seq 0 without one", async () => {
    const snapshot = { mmr_root: "0x" + "07".repeat(32), start_seq: 5n, leaf_count: 10n };
    expect(await getSnapshot(chain({ now: 0, snapshot }), 1n)).toEqual({
      mmrRoot: new Uint8Array(32).fill(7),
      startSeq: 5n,
      leafCount: 10n,
    });
    expect(await getSnapshot(chain({ now: 0 }), 1n)).toEqual({
      mmrRoot: new Uint8Array(32),
      startSeq: 0n,
      leafCount: 0n,
    });
  });
});

describe("checkpointConsistencyProof", () => {
  // An MMR of two leaves. The snapshot is its first leaf, whose hash is its
  // only peak and its root; the proof's one item is the second leaf's hash.
  const first = new Uint8Array(32).fill(1);
  const second = new Uint8Array(32).fill(2);
  const proof = { prev_peaks: [toHex(first)], items: [toHex(second)] };
  const appended: ProviderCommit = {
    agreement_id: 7,
    mmr_root: toHex(hashChildren(first, second)),
    start_seq: 0,
    leaf_count: 2,
    provider_signature: "0x",
  };
  const client = makeSigner("//Bob");
  const provider = { address: PROVIDER };

  function chainWithSnapshot(snapshot?: { mmr_root: string; start_seq: bigint; leaf_count: bigint }): ParachainApi {
    return {
      query: {
        StorageProvider: {
          Buckets: { getValue: async () => ({ snapshot: snapshot && { commitment: snapshot } }) },
          Providers: {
            getValue: async () => ({ multiaddr: new TextEncoder().encode("/ip4/127.0.0.1/tcp/3333/http") }),
          },
        },
      },
    } as unknown as ParachainApi;
  }
  const snapshot = { mmr_root: toHex(first), start_seq: 0n, leaf_count: 1n };

  /** The provider node answers `GET /checkpoint-signature` with `commit` and `consistency_proof`. */
  function serve(commit: ProviderCommit, consistencyProof?: typeof proof) {
    const fetchMock = vi.fn(async (_url: string | URL) =>
      new Response(
        JSON.stringify({
          ...commit,
          provider_signatures: [{ signer: PROVIDER, signature: "0x01" }],
          consistency_proof: consistencyProof,
        }),
      ),
    );
    vi.stubGlobal("fetch", fetchMock);
    return fetchMock;
  }

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("needs no proof without a snapshot with leaves, for a deletion, or for the snapshot itself", async () => {
    const fetchMock = serve(appended, proof);
    const signers = (commit: ProviderCommit) => [{ provider, commit }];
    expect(await checkpointConsistencyProof(chainWithSnapshot(), client, 1n, signers(appended))).toBeUndefined();
    const empty = { ...snapshot, leaf_count: 0n };
    expect(await checkpointConsistencyProof(chainWithSnapshot(empty), client, 1n, signers(appended))).toBeUndefined();
    const deletion = { ...appended, start_seq: 1, leaf_count: 1 };
    expect(await checkpointConsistencyProof(chainWithSnapshot(snapshot), client, 1n, signers(deletion))).toBeUndefined();
    const same = { ...appended, mmr_root: snapshot.mmr_root, leaf_count: 1 };
    expect(await checkpointConsistencyProof(chainWithSnapshot(snapshot), client, 1n, signers(same))).toBeUndefined();
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("takes a proof a commit carries if it verifies against the snapshot", async () => {
    const fetchMock = serve(appended);
    const carried = { ...appended, consistency_proof: proof };
    expect(await checkpointConsistencyProof(chainWithSnapshot(snapshot), client, 1n, [{ provider, commit: carried }])).toEqual(proof);
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("requests the proof from the first signer's node when no commit carries one that verifies", async () => {
    const fetchMock = serve(appended, proof);
    const stale = { ...appended, consistency_proof: { prev_peaks: [toHex(second)], items: [toHex(first)] } };
    expect(await checkpointConsistencyProof(chainWithSnapshot(snapshot), client, 1n, [{ provider, commit: stale }])).toEqual(proof);
    const url = new URL(fetchMock.mock.calls[0][0]);
    expect(url.origin).toBe("http://127.0.0.1:3333");
    expect(url.searchParams.get("prev_leaf_count")).toBe("1");
  });

  it("rejects a node with another commitment or without a proof", async () => {
    const signers = [{ provider, commit: appended }];
    serve({ ...appended, leaf_count: 3, mmr_root: toHex(second) });
    await expect(checkpointConsistencyProof(chainWithSnapshot(snapshot), client, 1n, signers)).rejects.toThrow(
      /has another commitment/,
    );
    serve(appended);
    await expect(checkpointConsistencyProof(chainWithSnapshot(snapshot), client, 1n, signers)).rejects.toThrow(
      /returned no consistency proof/,
    );
  });
});
