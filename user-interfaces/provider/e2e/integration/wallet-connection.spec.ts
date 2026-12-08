// SPDX-License-Identifier: GPL-3.0-only

import { Dave } from "@web3-storage/test-helpers";
import {
  expect,
  installMockExtension,
  makeLocalPageFixture,
} from "@web3-storage/test-helpers/playwright";

const EXTENSION_ACCOUNT_NAME = "Mock Extension Account";

const test = makeLocalPageFixture({
  localStorage: {
    "web3-storage-selected-network": "local",
  },
  beforeGoto: (page) =>
    installMockExtension(page, {
      accounts: [{ address: Dave.address, name: EXTENSION_ACCOUNT_NAME }],
    }),
});

test.describe.configure({ mode: "serial" });

async function connectExtension(page: import("@playwright/test").Page) {
  await page.getByTestId("wallet-button").click();
  await page.getByTestId("wallet-connect-extension").click();
  await page.getByRole("dialog").getByText(/polkadot/i).first().click();
  await expect(page.getByTestId("wallet-account-name")).toHaveText(
    EXTENSION_ACCOUNT_NAME,
    { timeout: 15_000 },
  );
}

test("connecting the extension shows its account name", async ({ localPage }) => {
  await expect(localPage.getByTestId("wallet-account-name")).toHaveText("Connect Wallet");
  await connectExtension(localPage);
});

test("extension connection is restored after reload", async ({ localPage }) => {
  await connectExtension(localPage);
  await localPage.reload();
  await expect(localPage.getByTestId("wallet-account-name")).toHaveText(
    EXTENSION_ACCOUNT_NAME,
    { timeout: 30_000 },
  );
});

test("disconnect returns to the disconnected state", async ({ localPage }) => {
  await connectExtension(localPage);
  await localPage.getByTestId("wallet-button").click();
  await localPage.getByTestId("wallet-disconnect").click();
  await expect(localPage.getByTestId("wallet-account-name")).toHaveText("Connect Wallet");
  await localPage.reload();
  await expect(localPage.getByTestId("wallet-account-name")).toHaveText("Connect Wallet", {
    timeout: 30_000,
  });
});

test("switching from the extension to a dev account shows the dev name", async ({
  localPage,
}) => {
  await connectExtension(localPage);
  await localPage.getByTestId("wallet-button").click();
  await localPage.getByTestId("wallet-dev-account-bob").click();
  await expect(localPage.getByTestId("wallet-account-name")).toHaveText("Bob");
  await localPage.getByTestId("wallet-button").click();
  await expect(
    localPage.getByTestId(`wallet-extension-account-${Dave.address}`),
  ).toHaveCount(0);
  expect(
    await localPage.evaluate((k) => localStorage.getItem(k), "provider-dashboard.wallet.dev-account"),
  ).toBe("Bob");
});
