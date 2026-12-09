// SPDX-License-Identifier: GPL-3.0-only

import { test, expect } from "../fixtures";
import { Alice, Bob, Charlie } from "@web3-storage/test-helpers";
import { expectBestBlockToAdvance } from "@web3-storage/test-helpers/playwright";

test.describe.configure({ mode: "serial" });

test("app loads and shows the sidebar", async ({ localPage }) => {
  await expect(localPage.getByText("S3 Storage")).toBeVisible();
  await expect(localPage.getByTestId("block-number")).toBeVisible();
});

test("chain produces blocks (best-block liveness)", async ({ localPage }) => {
  await expectBestBlockToAdvance(localPage);
});

test("wallet menu opens and Bob is selected by default", async ({ localPage }) => {
  await expect(localPage.getByTestId("wallet-account-name")).toHaveText("Bob");
  await localPage.getByTestId("wallet-button").click();
  await expect(localPage.getByTestId("wallet-menu")).toBeVisible();
  await expect(localPage.getByTestId(`wallet-extension-account-${Alice.address}`)).toBeVisible();
  await expect(localPage.getByTestId(`wallet-extension-account-${Bob.address}`)).toBeVisible();
});

test("switching to Charlie updates the account name", async ({ localPage }) => {
  await localPage.getByTestId("wallet-button").click();
  await localPage.getByTestId(`wallet-extension-account-${Charlie.address}`).click();
  await expect(localPage.getByTestId("wallet-account-name")).toHaveText("Charlie");
});
