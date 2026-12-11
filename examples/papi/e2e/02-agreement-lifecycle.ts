// SPDX-License-Identifier: Apache-2.0

/**
 * E2E Workflow 02 — Agreement Lifecycle
 *
 * Accounts: //Alice (provider), //Bob (client), //Charlie (non-party)
 *
 * Agreements are opened by redeeming provider-signed terms. Bucket creation
 * and provider assignment are separate calls: `create_bucket_with_primary`
 * does both at once, or `create_bucket` then `add_primary_provider` against
 * the existing bucket. There is no request/accept/reject/withdraw step. Tests
 * cover both paths, end (Pay/Burn), and the on-chain/off-chain rejections
 * that replace the old request-flow failures.
 *
 * Usage: node e2e/02-agreement-lifecycle.js [chain_ws] [provider_url]
 */

import assert from "node:assert";
import { Enum } from "polkadot-api";
import {
  addPrimaryProvider,
  buildSignedTermsArgs,
  createBucket,
  endAgreement,
  ensureProviderRegistered,
  getProviderNodeInfo,
  makeSigner,
  READ_OPTS,
  sameAddress,
  updateProviderSettings,
  waitForRelayBlock,
} from "@web3-storage/sdk";
import {
  getFree,
  negotiateAndEstablish,
  negotiateSigned,
  runSuite,
  setupChain,
  submitTxExpectFailure,
} from "./helpers.js";

const CHAIN_WS = process.argv[2] || "ws://127.0.0.1:2222";
const PROVIDER_URL = process.argv[3] || "http://127.0.0.1:3333";

async function main() {
  const provider = makeSigner("//Alice");
  const client = makeSigner("//Bob");
  const charlie = makeSigner("//Charlie");

  const { papi, api } = await setupChain(CHAIN_WS);
  await ensureProviderRegistered(api, provider, PROVIDER_URL);

  const maxBytes = 1_048_576n; // 1 MiB
  const duration = 10;

  const tests: Array<{ name: string; fn: () => Promise<void> }> = [];

  // ── Success ───────────────────────────────────────────────────────────────

  tests.push({
    name: "2.1 Establish storage agreement",
    fn: async () => {
      const { bucketId } = await negotiateAndEstablish(api, PROVIDER_URL, client, provider, {
        maxBytes,
        duration,
      });
      // Bucket created with the client as admin and the provider as primary.
      const bucket = (await api.query.StorageProvider.Buckets.getValue(bucketId, READ_OPTS))!;
      assert.ok(
        bucket.primary_providers.some((p: string) => sameAddress(p, provider.address)),
        "Provider should be in primary_providers"
      );
      const agreement = (await api.query.StorageProvider.StorageAgreements.getValue(
        bucketId,
        provider.address,
        READ_OPTS
      ))!;
      assert.ok(agreement, "Agreement should exist immediately after establish");
      assert.strictEqual(agreement.max_bytes, maxBytes, "max_bytes should match the signed terms");
    },
  });

  tests.push({
    name: "2.2 End agreement (Pay)",
    fn: async () => {
      const { bucketId } = await negotiateAndEstablish(api, PROVIDER_URL, client, provider, {
        maxBytes,
        duration,
      });
      const agreement = (await api.query.StorageProvider.StorageAgreements.getValue(
        bucketId,
        provider.address,
        READ_OPTS
      ))!;
      const expiresAt = Number(agreement.expires_at);
      console.log("    Waiting for expiry at block %d...", expiresAt);
      await waitForRelayBlock(papi, api, expiresAt);
      const provBefore = await getFree(api, provider);
      await endAgreement(api, client, provider, bucketId, "Pay");
      const provAfter = await getFree(api, provider);
      assert.ok(provAfter >= provBefore, "Provider should be paid (or unchanged) on Pay");
    },
  });

  tests.push({
    name: "2.3 End agreement (Burn)",
    fn: async () => {
      // Use larger max_bytes so payment_locked (= price_per_byte × max_bytes × duration)
      // exceeds the existential deposit. With price_per_byte=1 and duration=10:
      //   1 × 1_073_741_824 × 10 = 10,737,418,240 > ED (1,000,000,000)
      // Otherwise the treasury transfer fails with Token::BelowMinimum when the
      // treasury account doesn't exist yet.
      const burnMaxBytes = 1_073_741_824n; // 1 GiB
      const { bucketId } = await negotiateAndEstablish(api, PROVIDER_URL, client, provider, {
        maxBytes: burnMaxBytes,
        duration,
      });
      const agreement = (await api.query.StorageProvider.StorageAgreements.getValue(
        bucketId,
        provider.address,
        READ_OPTS
      ))!;
      console.log("    Waiting for expiry at block %d...", Number(agreement.expires_at));
      await waitForRelayBlock(papi, api, Number(agreement.expires_at));
      const result = await endAgreement(api, client, provider, bucketId, "Burn", {
        burn_percent: 100,
      });
      const events = api.event.StorageProvider.AgreementEnded.filter(result.events as never);
      assert.strictEqual(events.length, 1, "Expected AgreementEnded event");
    },
  });

  // ── Failure ───────────────────────────────────────────────────────────────

  tests.push({
    name: "2.4 End agreement fails for a non-owner and before expiry",
    fn: async () => {
      const { bucketId } = await negotiateAndEstablish(api, PROVIDER_URL, client, provider, {
        maxBytes,
        duration: 50,
      });
      const tx = api.tx.StorageProvider.end_agreement({
        bucket_id: bucketId,
        provider: provider.address,
        action: Enum("Pay"),
      });
      // Charlie does not own the agreement.
      await submitTxExpectFailure(tx, charlie.signer, "NotAgreementOwner", "2.4");
      // The owner cannot end the agreement before it expires.
      await submitTxExpectFailure(tx, client.signer, "AgreementNotExpired", "2.4");
    },
  });

  tests.push({
    name: "2.5 Owner mismatch on redeem",
    fn: async () => {
      // Terms are signed for Bob; Charlie must not be able to redeem them.
      const signed = await negotiateSigned(api, PROVIDER_URL, client, provider, {
        maxBytes,
        duration,
      });
      const tx = api.tx.StorageProvider.create_bucket_with_primary({
        ...buildSignedTermsArgs(provider, signed),
        visibility: Enum("Private"),
      });
      await submitTxExpectFailure(tx, charlie.signer, "TermsOwnerMismatch", "2.5");
    },
  });

  tests.push({
    name: "2.6 Nonce replay rejected",
    fn: async () => {
      // Redeem a quote once, then replay the exact same signed bundle.
      const signed = await negotiateSigned(api, PROVIDER_URL, client, provider, {
        maxBytes,
        duration,
      });
      const args = {
        ...buildSignedTermsArgs(provider, signed),
        visibility: Enum("Private"),
      };
      await api.tx.StorageProvider.create_bucket_with_primary(args).createAndSubmit(client.signer);
      const replay = api.tx.StorageProvider.create_bucket_with_primary(args);
      await submitTxExpectFailure(replay, client.signer, "NonceMismatch", "2.6");
    },
  });

  tests.push({
    name: "2.7 Provider refuses duration too short",
    fn: async () => {
      // The provider node signs only within its [min_duration, max_duration]
      // window, so an out-of-range quote is rejected off-chain (HTTP 422).
      await assertNegotiateRejects(
        () => negotiateSigned(api, PROVIDER_URL, client, provider, { maxBytes, duration: 1 }),
        "duration_out_of_bounds",
        "2.7"
      );
    },
  });

  tests.push({
    name: "2.8 Provider refuses duration too long",
    fn: async () => {
      await assertNegotiateRejects(
        () =>
          negotiateSigned(api, PROVIDER_URL, client, provider, {
            maxBytes,
            duration: 999_999_999,
          }),
        "duration_out_of_bounds",
        "2.8"
      );
    },
  });

  tests.push({
    name: "2.9 Provider refuses price below listed",
    fn: async () => {
      // The node refuses to sign terms priced below its listed
      // price_per_byte (Alice lists 1), since the chain treats its
      // signature as consent to those terms.
      await assertNegotiateRejects(
        () =>
          negotiateSigned(api, PROVIDER_URL, client, provider, {
            maxBytes,
            duration,
            pricePerByte: 0n,
          }),
        "price_below_listed",
        "2.9"
      );
    },
  });

  tests.push({
    name: "2.9b min_agreement_bytes: provider refuses and chain rejects bytes below the minimum",
    fn: async () => {
      const stored = (await api.query.StorageProvider.Providers.getValue(
        provider.address,
        READ_OPTS,
      ))!;
      const original = {
        min_duration: stored.settings.min_duration,
        max_duration: stored.settings.max_duration,
        price_per_byte: stored.settings.price_per_byte,
        accepting_primary: stored.settings.accepting_primary,
        replica_sync_price: stored.settings.replica_sync_price ?? undefined,
        accepting_extensions: stored.settings.accepting_extensions,
        max_capacity: stored.settings.max_capacity,
        min_agreement_bytes: stored.settings.min_agreement_bytes,
      };
      // Signed while the provider has no minimum, redeemed after it raises one.
      const earlier = await negotiateSigned(api, PROVIDER_URL, client, provider, {
        maxBytes,
        duration,
      });
      await updateProviderSettings(api, provider, { ...original, min_agreement_bytes: maxBytes + 1n });
      await waitForNodeMinAgreementBytes(maxBytes + 1n);
      try {
        await assertNegotiateRejects(
          () => negotiateSigned(api, PROVIDER_URL, client, provider, { maxBytes, duration }),
          "max_bytes_below_minimum",
          "2.9b"
        );
        const tx = api.tx.StorageProvider.create_bucket_with_primary({
          ...buildSignedTermsArgs(provider, earlier),
          visibility: Enum("Private"),
        });
        await submitTxExpectFailure(tx, client.signer, "MaxBytesBelowMinimum", "2.9b");
      } finally {
        await updateProviderSettings(api, provider, original);
        await waitForNodeMinAgreementBytes(original.min_agreement_bytes);
      }
    },
  });

  tests.push({
    name: "2.10 create_bucket then add_primary_provider",
    fn: async () => {
      const { bucketId } = await createBucket(api, client);
      const empty = (await api.query.StorageProvider.Buckets.getValue(bucketId, READ_OPTS))!;
      assert.strictEqual(
        empty.primary_providers.length,
        0,
        "create_bucket should leave the bucket without providers"
      );

      // The quote names this bucket, so it is redeemable only against it.
      const signed = await negotiateSigned(api, PROVIDER_URL, client, provider, {
        maxBytes,
        duration,
        bucketId,
      });
      await addPrimaryProvider(api, client, provider, signed);

      const [bucket, agreement] = await Promise.all([
        api.query.StorageProvider.Buckets.getValue(bucketId, READ_OPTS),
        api.query.StorageProvider.StorageAgreements.getValue(bucketId, provider.address, READ_OPTS),
      ]);
      assert.ok(
        bucket!.primary_providers.some((p: string) => sameAddress(p, provider.address)),
        "Provider should be in primary_providers after add_primary_provider"
      );
      assert.ok(agreement, "Agreement should exist after add_primary_provider");
    },
  });

  tests.push({
    name: "2.11 add_primary_provider rejects a quote for another bucket",
    fn: async () => {
      const { bucketId } = await createBucket(api, client);
      const { bucketId: other } = await createBucket(api, client);

      // Signed for `other`, submitted against `bucketId`.
      const signed = await negotiateSigned(api, PROVIDER_URL, client, provider, {
        maxBytes,
        duration,
        bucketId: other,
      });
      const tx = api.tx.StorageProvider.add_primary_provider({
        bucket_id: bucketId,
        ...buildSignedTermsArgs(provider, signed),
      });
      await submitTxExpectFailure(tx, client.signer, "TermsBucketMismatch", "2.11");
    },
  });

  await runSuite("02 — Agreement Lifecycle", tests, { api, papi });
  papi.destroy();
}

/**
 * Wait until the provider node reports `minAgreementBytes` in its settings. The node
 * reads its settings from finalized blocks, so it lags the best block that
 * `updateProviderSettings` waits for.
 */
async function waitForNodeMinAgreementBytes(minAgreementBytes: bigint) {
  const deadline = Date.now() + 60_000;
  while (Date.now() < deadline) {
    const { provider_registration_info } = await getProviderNodeInfo(PROVIDER_URL);
    if (
      provider_registration_info != null &&
      BigInt(provider_registration_info.settings.min_agreement_bytes) === minAgreementBytes
    ) {
      return;
    }
    await new Promise((resolve) => setTimeout(resolve, 1000));
  }
  throw new Error(`provider node did not report min_agreement_bytes ${minAgreementBytes} within 60s`);
}

/**
 * Assert that a `/negotiate` call rejects with the expected error code. The
 * `negotiateTerms` helper throws an `HttpError` on a non-2xx response; its
 * `code` is the node's machine-readable error string, and the message is
 * readable text (or the raw body when the node sent no JSON error).
 */
async function assertNegotiateRejects(
  fn: () => Promise<unknown>,
  expectedError: string,
  label: string
) {
  try {
    await fn();
  } catch (err) {
    const { message, code } = err as Error & { code?: string };
    if (code === expectedError) return;
    throw new Error(
      `${label}: expected /negotiate to reject with "${expectedError}", got "${message}"`
    );
  }
  throw new Error(
    `${label}: expected /negotiate to reject with "${expectedError}", but it succeeded`
  );
}

main()
  .catch((err) => {
    console.error(err);
    process.exitCode = 1;
  })
  .finally(() => {
    process.exit(process.exitCode || 0);
  });
