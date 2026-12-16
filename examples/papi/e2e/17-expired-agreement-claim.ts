// SPDX-License-Identifier: Apache-2.0

/**
 * E2E Workflow 17 — The Provider Node Claims an Expired Agreement
 *
 * Accounts: //Alice (sudo), //Charlie (provider node 2), //Dave (bucket owner)
 *
 * The provider node claims its agreements past `expires_at +
 * SettlementTimeout` on its own. The test shortens `SettlementTimeout` with
 * sudo, opens a short agreement that the owner never ends, and waits until
 * the agreement no longer exists on chain. No other account in the test
 * claims, so the removal shows that the node submitted
 * `claim_expired_agreement`.
 *
 * The test uses the second provider node, because //Alice signs the sudo
 * calls and a node that signs with the same account would use the same
 * nonces. That node needs a short claim interval:
 * `CLAIM_INTERVAL=10 just start-second-provider`. The default is 12 hours.
 *
 * Usage: node e2e/17-expired-agreement-claim.js [chain_ws] [provider_url] [second_provider_url]
 */

import assert from "node:assert";
import { Binary } from "polkadot-api";
import {
  ensureProviderRegistered,
  makeSigner,
  READ_OPTS,
  submitTx,
  updateProviderMultiaddr,
  waitForRelayBlock,
} from "@web3-storage/sdk";
import { negotiateAndEstablish, runSuite, setupChain } from "./helpers.js";

const CHAIN_WS = process.argv[2] || "ws://127.0.0.1:2222";
const SECOND_PROVIDER_URL = process.argv[4] || "http://127.0.0.1:3334";

/** Storage key of the `SettlementTimeout` parameter: twox_128(":SettlementTimeout:"). */
const SETTLEMENT_TIMEOUT_KEY = Binary.fromHex("0x97b9a1825097a548d5a5699955279fdf");

/** `SettlementTimeout` during the test, in anchor blocks. */
const SHORT_TIMEOUT = 2;

/** How long the node may take to claim once the agreement is claimable. */
const CLAIM_DEADLINE_MS = 120_000;

async function main() {
  const sudoAccount = makeSigner("//Alice");
  const provider = makeSigner("//Charlie");
  const owner = makeSigner("//Dave");

  const { papi, api } = await setupChain(CHAIN_WS);
  await ensureProviderRegistered(api, provider, SECOND_PROVIDER_URL);
  const multiaddr = `/ip4/127.0.0.1/tcp/${new URL(SECOND_PROVIDER_URL).port}`;
  const info = await api.query.StorageProvider.Providers.getValue(provider.address, READ_OPTS);
  if (new TextDecoder().decode(info!.multiaddr) !== multiaddr) {
    await updateProviderMultiaddr(api, provider, multiaddr);
  }

  const sudo = (call: { decodedCall: unknown }, label: string) =>
    submitTx(api.tx.Sudo.sudo({ call: call.decodedCall as never }), sudoAccount.signer, {
      mode: "finalized",
      label,
    });

  const tests: Array<{ name: string; fn: () => Promise<void> }> = [];

  tests.push({
    name: "17.1 The node claims an agreement past the settlement window",
    fn: async () => {
      // u32 SCALE encoding of SHORT_TIMEOUT.
      const value = new Uint8Array(4);
      new DataView(value.buffer).setUint32(0, SHORT_TIMEOUT, true);
      await sudo(
        api.tx.System.set_storage({ items: [[SETTLEMENT_TIMEOUT_KEY, value]] }),
        "set SettlementTimeout",
      );
      try {
        const { bucketId } = await negotiateAndEstablish(
          api,
          SECOND_PROVIDER_URL,
          owner,
          provider,
          { maxBytes: 1_048_576n, duration: 10 },
          true,
        );
        const agreement = await api.query.StorageProvider.StorageAgreements.getValue(
          bucketId,
          provider.address,
          READ_OPTS,
        );
        assert.ok(agreement, "the agreement must exist after the establish");

        const claimableAfter = Number(agreement.expires_at) + SHORT_TIMEOUT;
        console.log("    Waiting for the anchor block to pass %d...", claimableAfter);
        await waitForRelayBlock(papi, api, claimableAfter);

        const started = Date.now();
        for (;;) {
          const current = await api.query.StorageProvider.StorageAgreements.getValue(
            bucketId,
            provider.address,
            READ_OPTS,
          );
          if (current === undefined) break;
          assert.ok(
            Date.now() - started < CLAIM_DEADLINE_MS,
            `the node did not claim bucket ${bucketId} within ${CLAIM_DEADLINE_MS}ms; ` +
              "start it with a short --claim-interval",
          );
          await new Promise((resolve) => setTimeout(resolve, 2000));
        }
      } finally {
        // Back to the runtime default.
        await sudo(
          api.tx.System.kill_storage({ keys: [SETTLEMENT_TIMEOUT_KEY] }),
          "reset SettlementTimeout",
        );
      }
    },
  });

  await runSuite("17 — The Provider Node Claims an Expired Agreement", tests, undefined);
}

main()
  .catch((err) => {
    console.error(err);
    process.exitCode = 1;
  })
  .finally(() => {
    process.exit(process.exitCode || 0);
  });
