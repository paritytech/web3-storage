// SPDX-License-Identifier: GPL-3.0-only

/**
 * Provider reload-survival specs.
 *
 * Network selection + wallet account persist across reload. The fixture
 * pre-injects `provider-dashboard.wallet.extension` and the local network;
 * these should still be in effect after reload.
 */
import { test, expect } from "../fixtures";

test.describe.configure({ mode: "serial" });
test.setTimeout(60_000);

test("network selection persists across reload", async ({ localPage }) => {
  await localPage.reload();
  // After reload we should still be connected to the local chain — block-number
  // becomes visible once a finalized block lands.
  await expect(localPage.getByTestId("block-number")).toBeVisible({ timeout: 60_000 });
});

test("extension account persists across reload", async ({ localPage }) => {
  await localPage.reload();
  await expect(localPage.getByTestId("block-number")).toBeVisible({ timeout: 60_000 });
  await expect(localPage.getByTestId("wallet-account-name")).toHaveText("Eve", {
    timeout: 30_000,
  });
});
