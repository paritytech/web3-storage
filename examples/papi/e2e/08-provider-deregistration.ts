// SPDX-License-Identifier: Apache-2.0

/**
 * E2E Workflow 08 — Provider Deregistration
 *
 * Accounts: //Alice (provider w/ node), //Ferdie (bare provider), //Dave (client)
 *
 * Deregistration is one step. Ferdie is a bare registration (no node) that
 * deregisters for real. Agreements are opened by redeeming provider-signed
 * terms, so the "active agreements block deregister" test uses Alice, the
 * only provider with a node that can sign valid terms.
 *
 * Usage: node --import tsx e2e/08-provider-deregistration.ts [chain_ws] [provider_url]
 */

import assert from "node:assert";
import {
  deregisterProvider,
  ensureProviderRegistered,
  makeSigner,
  READ_OPTS,
} from "@web3-storage/sdk";
import { negotiateAndEstablish, runSuite, submitTxExpectFailure, setupChain } from "./helpers.js";

const CHAIN_WS = process.argv[2] || "ws://127.0.0.1:2222";
const PROVIDER_URL = process.argv[3] || "http://127.0.0.1:3333";

async function main() {
  const provider = makeSigner("//Alice");
  const dave = makeSigner("//Dave");
  const ferdie = makeSigner("//Ferdie");

  const { papi, api } = await setupChain(CHAIN_WS);

  // Alice runs the provider node — used for the active-agreement test, since
  // only her key produces signatures the chain accepts.
  await ensureProviderRegistered(api, provider, PROVIDER_URL);

  // Ferdie is a bare provider registration (no node) that deregisters.
  await ensureProviderRegistered(api, ferdie, PROVIDER_URL);

  const hasStakeHold = async () => {
    const holds = await api.query.Balances.Holds.getValue(ferdie.address, READ_OPTS);
    return holds.some(
      (h: any) => h.id.type === "StorageProvider" && h.id.value.type === "ProviderStake",
    );
  };

  const tests: Array<{ name: string; fn: () => Promise<void> }> = [];

  // ── Success ───────────────────────────────────────────────────────────────

  tests.push({
    name: "8.1 Deregister (no active agreements)",
    fn: async () => {
      const before = (await api.query.StorageProvider.Providers.getValue(ferdie.address, READ_OPTS))!;
      assert.strictEqual(before.committed_bytes, 0n, "Ferdie should have no active agreements");
      assert.strictEqual(before.pending_challenges, 0, "Ferdie should have no pending challenges");
      assert.ok(await hasStakeHold(), "Ferdie should have a stake hold");
      const result = await deregisterProvider(api, ferdie);
      const events = api.event.StorageProvider.ProviderDeregistered.filter(result.events as never);
      assert.strictEqual(events.length, 1, "Expected ProviderDeregistered event");
      assert.strictEqual(events[0].payload.stake_returned, before.stake, "Stake returned should equal the registered stake");
      const after = await api.query.StorageProvider.Providers.getValue(ferdie.address, READ_OPTS);
      assert.strictEqual(after, undefined, "Providers entry should be removed");
      assert.strictEqual(await hasStakeHold(), false, "Stake hold should be released");
    },
  });

  // ── Failure ───────────────────────────────────────────────────────────────

  tests.push({
    name: "8.2 Deregister with active agreements",
    fn: async () => {
      // Open an agreement against Alice so she has committed_bytes > 0, then
      // confirm she can't deregister while it's active.
      await negotiateAndEstablish(api, PROVIDER_URL, dave, provider, {
        maxBytes: 1_048_576n,
        duration: 100,
      });
      const info = (await api.query.StorageProvider.Providers.getValue(
        provider.address,
        READ_OPTS
      ))!;
      assert.ok(info.committed_bytes > 0n, "Alice should have an active agreement");
      const tx = api.tx.StorageProvider.deregister_provider();
      await submitTxExpectFailure(tx, provider.signer, "ProviderHasActiveAgreements", "8.2");
    },
  });

  tests.push({
    name: "8.3 Non-provider deregisters",
    fn: async () => {
      const tx = api.tx.StorageProvider.deregister_provider();
      await submitTxExpectFailure(tx, dave.signer, "ProviderNotFound", "8.3");
    },
  });

  await runSuite("08 — Provider Deregistration", tests, { api, papi });
  papi.destroy();
}

main().catch((err) => {
  console.error(err);
  process.exitCode = 1;
}).finally(() => {
  process.exit(process.exitCode || 0);
});
