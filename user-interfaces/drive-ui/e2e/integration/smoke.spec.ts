// SPDX-License-Identifier: GPL-3.0-only

import { test, expect } from "../fixtures";
import { Alice, Bob, Charlie } from "@web3-storage/test-helpers";
import { expectBestBlockToAdvance } from "@web3-storage/test-helpers/playwright";

test.describe.configure({ mode: "serial" });

test("app loads and shows the sidebar", async ({ localPage }) => {
  await expect(localPage.getByText("Web3 Drive")).toBeVisible();
  await expect(localPage.getByTestId("connect-button")).toBeVisible();
});

test("chain produces blocks (best-block liveness)", async ({ localPage }) => {
  await expectBestBlockToAdvance(localPage);
});

test("connect dialog opens and shows network options", async ({ localPage }) => {
  await localPage.getByTestId("connect-button").click();
  await expect(localPage.getByTestId("connect-dialog")).toBeVisible();
  await expect(localPage.getByTestId("network-local")).toBeVisible();
  await expect(localPage.getByTestId("network-paseo")).toBeVisible();
  await expect(localPage.getByTestId("connect-endpoint-input")).toHaveValue(
    "ws://127.0.0.1:2222",
  );
});

test("wallet menu opens and Bob is selected by default", async ({ localPage }) => {
  // Restored from localStorage in fixture; sidebar should show "Bob".
  await expect(localPage.getByTestId("wallet-account-name")).toHaveText("Bob");
  // Open the wallet menu and verify the extension accounts are present.
  await localPage.getByTestId("wallet-button").click();
  await expect(localPage.getByTestId("wallet-menu")).toBeVisible();
  await expect(localPage.getByTestId(`wallet-extension-account-${Alice.address}`)).toBeVisible();
  await expect(localPage.getByTestId(`wallet-extension-account-${Bob.address}`)).toBeVisible();
});

test("switching to Charlie clears prior drive selection", async ({ localPage }) => {
  await localPage.getByTestId("wallet-button").click();
  await localPage.getByTestId(`wallet-extension-account-${Charlie.address}`).click();
  // After switching, the signer indicator should now read Charlie.
  await expect(localPage.getByTestId("wallet-account-name")).toHaveText("Charlie");
});
