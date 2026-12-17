// SPDX-License-Identifier: GPL-3.0-only

/**
 * Challenge spec.
 *
 * Bob creates a bucket on the node's provider (Alice), uploads a chunk and
 * checkpoints it. Bob then challenges Alice on the checkpoint. The provider
 * node answers every challenge against Alice by itself; the spec checks that
 * the Challenges page shows the challenge as responded.
 */
import { makeLocalPageFixture, expect } from "@web3-storage/test-helpers/playwright";
import { Alice, Bob, createBucketViaApi, getApi } from "@web3-storage/test-helpers";
import {
  challengeCheckpoint,
  fetchCheckpointSignature,
  getProviderAgreement,
  submitClientCheckpoint,
  uploadChunk,
  waitForChallengeDefended,
} from "@web3-storage/sdk";

const PROVIDER_URL = process.env.PROVIDER_URL ?? "http://127.0.0.1:3333";

const test = makeLocalPageFixture({
  localStorage: {
    "web3-storage-selected-network": "local",
    "provider-dashboard-wallet-mode": "dev",
    "provider-dashboard-wallet-account": Alice.address,
  },
});

test.setTimeout(240_000);

type ChallengeId = { deadline: number; index: number };

/**
 * Bob creates a bucket, commits one chunk, checkpoints it and challenges
 * Alice on that chunk with `challenge_checkpoint`: `challenge_offchain`
 * rejects a leaf that the snapshot covers.
 */
async function challengeNewBucket(label: string): Promise<ChallengeId> {
  const api = getApi();
  const { bucketId } = await createBucketViaApi(Bob);
  const agreement = await getProviderAgreement(api, bucketId, Alice.address);
  const upload = await uploadChunk(PROVIDER_URL, bucketId, `${label} @ ${Date.now()}`, Bob, agreement);
  const checkpoint = await fetchCheckpointSignature(PROVIDER_URL, bucketId, agreement.agreementId, Bob);
  await submitClientCheckpoint(api, Bob, bucketId, [{ provider: Alice, commit: checkpoint }]);
  return challengeCheckpoint(api, Bob, Alice, bucketId, upload.commit.leaf_indices[0]);
}

test("the Challenges page shows a challenge the node answered", async ({ localPage }) => {
  // The app records challenge events only while it is loaded, so load it
  // before the node answers.
  await localPage.getByTestId("nav-challenges").click();

  const challengeId = await challengeNewBucket("challenge-ui");
  await waitForChallengeDefended(getApi(), challengeId);

  const row = localPage.getByTestId(`challenge-row-${challengeId.deadline}-${challengeId.index}`);
  await expect(row.getByTestId("challenge-status")).toContainText("Responded", {
    timeout: 60_000,
  });
  await expect(row).not.toContainText("Slashed");
});
