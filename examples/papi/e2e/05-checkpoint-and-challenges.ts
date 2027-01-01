// SPDX-License-Identifier: Apache-2.0

/**
 * E2E Workflow 05 — Checkpoint and Challenges
 *
 * Accounts: //Alice (provider), //Bob (client)
 *
 * Tests: off-chain challenge, client checkpoint, on-chain challenges, cancel.
 * The provider node answers every challenge against Alice by itself; the
 * tests wait for its `ChallengeDefended`.
 *
 * Usage: node e2e/05-checkpoint-and-challenges.js [chain_ws] [provider_url]
 */

import assert from "node:assert";
import {
  asHex,
  cancelChallenge,
  challengeCheckpoint,
  challengeOffchain,
  decodeMultiSignature,
  ensureProviderRegistered,
  fetchCheckpointSignature,
  hexToBytes,
  makeSigner,
  setBucketVisibility,
  submitClientCheckpoint,
  toHex,
  uploadChunk,
  waitForChallengeDefended,
} from "@web3-storage/sdk";
import { ensureSoleAcceptingProvider } from "../support.js";
import { negotiateAndEstablish, runSuite, submitTxExpectFailure, setupChain } from "./helpers.js";

const CHAIN_WS = process.argv[2] || "ws://127.0.0.1:2222";
const PROVIDER_URL = process.argv[3] || "http://127.0.0.1:3333";

async function main() {
  const provider = makeSigner("//Alice");
  const client = makeSigner("//Bob");
  // Neither a member nor an agreement owner of the bucket below.
  const stranger = makeSigner("//Ferdie");

  const { papi, api } = await setupChain(CHAIN_WS);
  await ensureProviderRegistered(api, provider, PROVIDER_URL);
  const restore = await ensureSoleAcceptingProvider(api, provider);

  // Create a bucket + agreement + upload data for checkpoint tests.
  const maxBytes = 1_048_576n;
  const duration = 200;
  const { bucketId } = await negotiateAndEstablish(
    api,
    PROVIDER_URL,
    client,
    provider,
    { maxBytes, duration },
    true, // finalize: an immediate provider upload reads finalized membership
  );

  const payload = `checkpoint-test @ ${Date.now()}`;
  const upload = await uploadChunk(PROVIDER_URL, bucketId, payload, client);
  const uploadInfo = {
    leafIndex: upload.commit.leaf_indices[0],
    mmrRoot: upload.commit.mmr_root,
    startSeq: upload.commit.start_seq,
    leafCount: upload.commit.leaf_count,
    agreementId: upload.commit.agreement_id,
    providerSignature: upload.commit.provider_signature,
  };

  const tests: Array<{ name: string; fn: () => Promise<void> }> = [];

  // ── Success ───────────────────────────────────────────────────────────────

  tests.push({
    name: "5.1 Off-chain challenge, defended by the provider node",
    fn: async () => {
      // Before the checkpoint: challenge_offchain accepts only a leaf past
      // the end of the bucket's snapshot.
      const challengeId = await challengeOffchain(
        api,
        client,
        provider,
        bucketId,
        uploadInfo
      );
      assert.ok(challengeId.deadline, "Challenge should have a deadline");
      await waitForChallengeDefended(api, challengeId);
    },
  });

  tests.push({
    name: "5.2 Client checkpoint",
    fn: async () => {
      const ck = await fetchCheckpointSignature(PROVIDER_URL, bucketId, client);
      assert.ok(ck.mmr_root, "Checkpoint should have mmr_root");
      const result = await submitClientCheckpoint(api, client, bucketId, [{ provider, commit: ck }]);
      const events = api.event.StorageProvider.BucketCheckpointed.filter(result.events as never);
      assert.strictEqual(events.length, 1, "Expected BucketCheckpointed event");
    },
  });

  tests.push({
    name: "5.3 On-chain challenge, defended by the provider node",
    fn: async () => {
      const challengeId = await challengeCheckpoint(
        api,
        client,
        provider,
        bucketId,
        uploadInfo.leafIndex
      );
      assert.ok(challengeId.deadline, "Challenge should have a deadline");
      await waitForChallengeDefended(api, challengeId);
    },
  });

  // ── Failure ───────────────────────────────────────────────────────────────

  tests.push({
    name: "5.4 Challenge a provider not in the snapshot",
    fn: async () => {
      // challenge_checkpoint checks at creation that the provider signed the
      // snapshot. Bob did not sign it. (5.7 covers the leaf_index check.)
      const tx = api.tx.StorageProvider.challenge_checkpoint({
        bucket_id: bucketId,
        provider: client.address, // not in the snapshot's primary_providers
        target: { leaf_index: 0n, chunk_index: 0n },
      });
      await submitTxExpectFailure(tx, client.signer, "ProviderNotInSnapshot", "5.4");
    },
  });

  tests.push({
    name: "5.5 Private bucket blocks stranger challenges on the primary",
    fn: async () => {
      // The bucket was created with the wrapper default (Private): a signed
      // account that is neither a member nor a primary-agreement owner may
      // not challenge the primary.
      const tx = api.tx.StorageProvider.challenge_checkpoint({
        bucket_id: bucketId,
        provider: provider.address,
        target: { leaf_index: BigInt(uploadInfo.leafIndex), chunk_index: 0n },
      });
      await submitTxExpectFailure(tx, stranger.signer, "NotAuthorizedForPrivateBucket", "5.5");
    },
  });

  tests.push({
    name: "5.6 Publicized bucket: stranger challenge defended at zero provider cost",
    fn: async () => {
      await setBucketVisibility(api, client, bucketId, "Public");
      const challengeId = await challengeCheckpoint(
        api,
        stranger,
        provider,
        bucketId,
        uploadInfo.leafIndex
      );
      const defended = await waitForChallengeDefended(api, challengeId);
      // Public tier: the stranger's deposit reimburses the provider in full;
      // the provider bears nothing and its stake is never touched.
      assert.strictEqual(defended.provider_cost, 0n, "public defense must cost the provider 0");
      assert.ok(defended.challenger_cost > 0n, "the stranger pays the full deposit");
    },
  });

  tests.push({
    name: "5.7 Challenge a leaf not in the commitment",
    fn: async () => {
      // A challenge on a leaf the snapshot's leaf_count does not cover is
      // rejected at creation: no proof could defend it, so accepting it would
      // let anyone slash an honest provider via the timeout.
      const tx = api.tx.StorageProvider.challenge_checkpoint({
        bucket_id: bucketId,
        provider: provider.address,
        target: { leaf_index: 999n, chunk_index: 0n },
      });
      await submitTxExpectFailure(tx, client.signer, "LeafNotInCommitment", "5.7");
    },
  });

  tests.push({
    name: "5.8 Off-chain challenge on a checkpointed leaf",
    fn: async () => {
      // The snapshot covers the uploaded leaf since 5.2, so only
      // challenge_checkpoint can challenge it.
      const tx = api.tx.StorageProvider.challenge_offchain({
        bucket_id: bucketId,
        provider: provider.address,
        agreement_id: uploadInfo.agreementId,
        commitment: {
          mmr_root: asHex(uploadInfo.mmrRoot),
          start_seq: BigInt(uploadInfo.startSeq),
          leaf_count: BigInt(uploadInfo.leafCount),
        },
        target: { leaf_index: BigInt(uploadInfo.leafIndex), chunk_index: 0n },
        provider_signature: decodeMultiSignature(uploadInfo.providerSignature),
      });
      await submitTxExpectFailure(tx, client.signer, "LeafInSnapshot", "5.8");
    },
  });

  tests.push({
    name: "5.9 Challenger cancels a challenge the node cannot answer",
    fn: async () => {
      // The test signs, with Alice's key, a commitment to 1000 leaves the
      // node does not hold, so the node cannot build a proof and the cancel
      // cannot race the node's response. Leaf 999 is past the end of the
      // snapshot. The node logs one error for this challenge.
      const commitment = {
        mmr_root: new Uint8Array(32).fill(0xab),
        start_seq: BigInt(uploadInfo.startSeq),
        leaf_count: 1000n,
      };
      // SCALE `CommitmentPayload { version: 2, genesis_hash, bucket_id,
      // agreement_id, commitment }`.
      const genesisHash = hexToBytes((await papi.getChainSpecData()).genesisHash);
      const payload = new Uint8Array(1 + 32 + 8 + 4 + 32 + 8 + 8);
      const view = new DataView(payload.buffer);
      payload[0] = 2;
      payload.set(genesisHash, 1);
      view.setBigUint64(33, bucketId, true);
      view.setUint32(41, uploadInfo.agreementId, true);
      payload.set(commitment.mmr_root, 45);
      view.setBigUint64(77, commitment.start_seq, true);
      view.setBigUint64(85, commitment.leaf_count, true);
      const signature = provider.keypair!.sign(payload);

      const challengeId = await challengeOffchain(api, client, provider, bucketId, {
        agreementId: uploadInfo.agreementId,
        mmrRoot: toHex(commitment.mmr_root),
        startSeq: commitment.start_seq.toString(),
        leafCount: commitment.leaf_count.toString(),
        leafIndex: 999,
        // SCALE `MultiSignature::Sr25519`: variant byte 1, then the signature.
        providerSignature: toHex(new Uint8Array([1, ...signature])),
      });

      // Only the challenger may withdraw it.
      const tx = api.tx.StorageProvider.cancel_challenge({ challenge_id: challengeId });
      await submitTxExpectFailure(tx, provider.signer, "NotChallengeCreator", "5.9");
      const result = await cancelChallenge(api, client, challengeId);
      const events = api.event.StorageProvider.ChallengeCancelled.filter(result.events as never);
      assert.strictEqual(events.length, 1, "Expected ChallengeCancelled event");
      assert.ok(events[0].payload.deposit > 0n, "the released deposit is non-zero");
    },
  });

  await runSuite("05 — Checkpoint and Challenges", tests, { api, papi });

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
