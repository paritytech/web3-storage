// SPDX-License-Identifier: Apache-2.0

/**
 * E2E Workflow 14 - Provider stores only canonical chunk trees
 *
 * Accounts: //Alice (provider), //Bob (bucket admin)
 *
 * `PUT /node` stores only the nodes of a canonical tree: chunks of
 * `DEFAULT_CHUNK_SIZE` bytes except a shorter last chunk, and an odd last node
 * moves up a level unchanged. The provider cannot prove a chunk of a root with
 * another shape.
 *
 * 14.1 The provider stores and commits the canonical tree `R = H(H(c0, c1), c2)`
 *      over chunks of `DEFAULT_CHUNK_SIZE`, `DEFAULT_CHUNK_SIZE` and 10 bytes,
 *      and defends a challenge on chunk 2.
 * 14.2 `PUT /node` rejects the root of `H(c0, H(c1, c2))`: the pallet cannot
 *      verify a proof for `c2` against it, so a challenge on `c2` expires and
 *      slashes the provider.
 *
 * Usage: node --import tsx e2e/14-canonical-chunk-tree.ts [chain_ws] [provider_url]
 */

import assert from "node:assert";
import {
  bytesEq,
  challengeOffchain,
  commitDataRoots,
  computeCid,
  DEFAULT_CHUNK_SIZE,
  ensureProviderRegistered,
  makeSigner,
  merkleRoot,
  putChunk,
  putInternalNode,
  waitForChallengeDefended,
} from "@web3-storage/sdk";
import { ensureSoleAcceptingProvider } from "../support.js";
import { negotiateAndEstablish, putInternal, runSuite, setupChain } from "./helpers.js";

const CHAIN_WS = process.argv[2] || "ws://127.0.0.1:2222";
const PROVIDER_URL = process.argv[3] || "http://127.0.0.1:3333";

async function main() {
  const provider = makeSigner("//Alice");
  const owner = makeSigner("//Bob");

  const { papi, api } = await setupChain(CHAIN_WS);
  await ensureProviderRegistered(api, provider, PROVIDER_URL);
  const restore = await ensureSoleAcceptingProvider(api, provider);

  const { bucketId, agreement } = await negotiateAndEstablish(
    api,
    PROVIDER_URL,
    owner,
    provider,
    { maxBytes: 1_048_576n, duration: 200 },
    true, // finalize: the provider reads bucket membership from finalized state
  );

  async function putLeaves(sizes: number[]): Promise<Uint8Array[]> {
    const leaves: Uint8Array[] = [];
    for (const [i, size] of sizes.entries()) {
      const chunk = new Uint8Array(size).fill(i + 1);
      await putChunk(PROVIDER_URL, bucketId, chunk, owner);
      leaves.push(computeCid(chunk));
    }
    return leaves;
  }

  function assertNonCanonicalNode(err: unknown): true {
    const match = /^\/node: (\d{3}) (.*)$/s.exec((err as Error).message);
    assert.ok(match, `unexpected error: ${(err as Error).message}`);
    assert.strictEqual(match[1], "400");
    assert.strictEqual(JSON.parse(match[2]).error, "non_canonical_node");
    return true;
  }

  // Two full chunks and a 10-byte last chunk, shared by 14.1 and 14.2.
  const sizes = [DEFAULT_CHUNK_SIZE, DEFAULT_CHUNK_SIZE, 10];
  const leaves = await putLeaves(sizes);

  const tests: Array<{ name: string; fn: () => Promise<void> }> = [];

  tests.push({
    name: "14.1 The provider commits the canonical chunk tree and defends chunk 2",
    fn: async () => {
      const inner = await putInternal(PROVIDER_URL, bucketId, owner, leaves[0], leaves[1]);
      const root = await putInternal(PROVIDER_URL, bucketId, owner, inner, leaves[2]);
      assert.ok(bytesEq(root, merkleRoot(leaves)), "R must equal the canonical root");

      const size = sizes.reduce((total, chunk) => total + chunk, 0);
      const commit = await commitDataRoots(
        PROVIDER_URL,
        bucketId,
        [{ dataRoot: root, size }],
        owner,
        agreement,
      );
      const challengeId = await challengeOffchain(api, owner, provider, bucketId, {
        leafIndex: commit.leafIndices[0],
        mmrRoot: commit.mmrRoot,
        startSeq: commit.startSeq,
        leafCount: commit.leafCount,
        agreementId: commit.agreementId,
        providerSignature: commit.providerSignature,
        chunkIndex: 2n,
      });
      await waitForChallengeDefended(api, challengeId);
    },
  });

  tests.push({
    name: "14.2 PUT /node rejects the root of a chunk tree that leans right",
    fn: async () => {
      // R = H(c0, H(c1, c2)). `H(c1, c2)` is the canonical tree of its two
      // chunks, so the provider stores it. Under R its right child covers more
      // bytes than its left child.
      const inner = await putInternal(PROVIDER_URL, bucketId, owner, leaves[1], leaves[2]);

      await assert.rejects(
        putInternalNode(PROVIDER_URL, bucketId, leaves[0], inner, owner),
        assertNonCanonicalNode,
        "provider must not store a root it cannot prove",
      );
    },
  });

  await runSuite("14 - Provider signs only canonical chunk trees", tests, { api, papi });

  try {
    await restore();
  } catch {}
  papi.destroy();
}

main().catch((err) => {
  console.error(err);
  process.exitCode = 1;
}).finally(() => {
  process.exit(process.exitCode || 0);
});
