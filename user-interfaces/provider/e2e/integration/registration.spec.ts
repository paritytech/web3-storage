// SPDX-License-Identifier: GPL-3.0-only

/**
 * Provider registration spec (slow ~30s each).
 *
 * Wizard test uses Ferdie; globalSetup attempts to deregister Ferdie via
 * `cleanProviderRegistry` so this test exercises the fresh-registration
 * flow. The pallet's deregister is two-step (announce now, complete after
 * `DeregisterAnnouncementPeriod` = 48h), so on a chain that has already
 * seen a successful wizard run, Ferdie's `Providers` entry persists and
 * `register_provider` would reject with `ProviderAlreadyRegistered`. We
 * skip in that case rather than fail — re-runnability needs a fresh
 * chain. Settings test uses Eve, who's pre-registered by globalSetup.
 */
import { test, expect } from "../fixtures";
import { firstMatch, READ_OPTS } from "@web3-storage/sdk";
import { Eve, Ferdie, getApi, getDevSigner, type DevAccountName } from "@web3-storage/test-helpers";

test.describe.configure({ mode: "serial" });
test.setTimeout(180_000);

async function switchToAccount(page: import("@playwright/test").Page, name: DevAccountName) {
  await page.getByTestId("wallet-button").click();
  await page.getByTestId(`wallet-extension-account-${getDevSigner(name).address}`).click();
  await expect(page.getByTestId("wallet-account-name")).toContainText(name, {
    timeout: 30_000,
  });
}

test("fresh registration with Ferdie via wizard", async ({ localPage }) => {
  const existing = await getApi().query.StorageProvider.Providers.getValue(Ferdie.address);
  test.skip(
    existing !== undefined,
    "Ferdie is already registered on chain (likely from a prior wizard run); the runtime's two-step deregister can't fully remove the entry within a 48h test window. Restart the chain to re-run.",
  );

  await switchToAccount(localPage, "Ferdie");
  await localPage.getByTestId("nav-registration").click();

  // Step 1: connect (already connected; the wizard auto-advances).
  // Step 2: stake.
  await expect(localPage.getByTestId("registration-stake-input")).toBeVisible({
    timeout: 30_000,
  });
  await localPage.getByTestId("registration-stake-continue").click();

  // Step 3: settings.
  await expect(localPage.getByTestId("registration-multiaddr-input")).toBeVisible();
  await localPage.getByTestId("registration-multiaddr-input").fill("/ip4/127.0.0.1/tcp/3334");
  await localPage.getByTestId("registration-priceperbyte-input").fill("1");
  await localPage.getByTestId("registration-min-agreement-bytes-input").fill("2048");
  await localPage.getByTestId("registration-settings-continue").click();

  // Step 4: confirm + submit.
  await localPage.getByTestId("registration-submit").click();

  // After registration, the wizard redirects to SettingsManager (there's no
  // dedicated "complete" step — the Registered badge in the settings header
  // is the only "you're registered" notification the UI exposes).
  //
  // Budget: `submitRegisterProvider` submits two sequential extrinsics
  // (`register_provider` + `update_provider_settings`) and awaits
  // finalization on each (~24–36s per tx on a busy parachain), then
  // `loadProviderData` runs another batch of queries before SettingsManager
  // unblocks. Locally that's ~72s; on the CI parity-large runner it has
  // run past 120s. 150s sits comfortably inside the 180s spec budget while
  // absorbing the worst case.
  await expect(localPage.getByTestId("provider-registered-badge")).toBeVisible({
    timeout: 150_000,
  });

  const onchain = await getApi().query.StorageProvider.Providers.getValue(Ferdie.address);
  expect(onchain).toBeTruthy();
  expect(onchain!.settings.min_agreement_bytes).toBe(2048n);
});

test("wizard blocks min_agreement_bytes above a limited max_capacity", async ({ localPage }) => {
  // Dave is never registered by globalSetup or the other specs, so the wizard
  // shows. Nothing is submitted.
  await switchToAccount(localPage, "Dave");
  await localPage.getByTestId("nav-registration").click();
  await expect(localPage.getByTestId("registration-stake-input")).toBeVisible({
    timeout: 30_000,
  });
  await localPage.getByTestId("registration-stake-continue").click();

  const minAgreementBytes = localPage.getByTestId("registration-min-agreement-bytes-input");
  const error = localPage.getByTestId("registration-min-agreement-bytes-error");
  const continueButton = localPage.getByTestId("registration-settings-continue");

  await expect(minAgreementBytes).toHaveValue("0");
  await expect(localPage.getByText("0 = no minimum")).toBeVisible();
  await expect(error).toBeHidden();

  await localPage.getByTestId("registration-maxcapacity-input").fill("1000");
  await minAgreementBytes.fill("1001");
  await expect(error).toBeVisible();
  await expect(continueButton).toBeDisabled();

  await minAgreementBytes.fill("1000");
  await expect(error).toBeHidden();
  await expect(continueButton).toBeEnabled();

  await continueButton.click();
  await expect(localPage.getByText("Min Agreement Size")).toBeVisible();
  await expect(localPage.getByText("1000 B", { exact: true }).last()).toBeVisible();
});

test("settings update post-registration: pricePerByte round-trips", async ({
  localPage,
}) => {
  // Eve is pre-registered by globalSetup and the active account via
  // fixture localStorage; just navigate.
  await localPage.getByTestId("nav-registration").click();

  // Already-registered providers see the SettingsManager view, not the wizard.
  await expect(localPage.getByTestId("settings-priceperbyte-input")).toBeVisible({
    timeout: 30_000,
  });
  const newPrice = "2";
  await localPage.getByTestId("settings-priceperbyte-input").fill(newPrice);
  await localPage.getByTestId("settings-update").click();

  await firstMatch(
    getApi().query.StorageProvider.Providers.watchValue(Eve.address, READ_OPTS),
    ({ value }) => value?.settings?.price_per_byte?.toString() === newPrice,
    { timeoutMs: 60_000, description: `Eve's price_per_byte to become ${newPrice}` },
  );
});

test("settings update post-registration: replica_sync_price round-trips", async ({
  localPage,
}) => {
  await localPage.getByTestId("nav-registration").click();

  await expect(localPage.getByTestId("settings-replicasyncprice-input")).toBeVisible({
    timeout: 30_000,
  });
  const newPrice = "3";
  await localPage.getByTestId("settings-replicasyncprice-input").fill(newPrice);
  await localPage.getByTestId("settings-update").click();

  await firstMatch(
    getApi().query.StorageProvider.Providers.watchValue(Eve.address, READ_OPTS),
    ({ value }) => value?.settings?.replica_sync_price?.toString() === newPrice,
    { timeoutMs: 60_000, description: `Eve's replica_sync_price to become ${newPrice}` },
  );
});

test("settings update post-registration: min_agreement_bytes round-trips", async ({ localPage }) => {
  await localPage.getByTestId("nav-registration").click();

  await expect(localPage.getByTestId("settings-min-agreement-bytes-input")).toBeVisible({
    timeout: 30_000,
  });
  const newMinAgreementBytes = "4096";
  await localPage.getByTestId("settings-min-agreement-bytes-input").fill(newMinAgreementBytes);
  await localPage.getByTestId("settings-update").click();

  await firstMatch(
    getApi().query.StorageProvider.Providers.watchValue(Eve.address, READ_OPTS),
    ({ value }) => value?.settings?.min_agreement_bytes?.toString() === newMinAgreementBytes,
    { timeoutMs: 60_000, description: `Eve's min_agreement_bytes to become ${newMinAgreementBytes}` },
  );
});

test("settings form blocks min_agreement_bytes above a limited max_capacity", async ({ localPage }) => {
  await localPage.getByTestId("nav-registration").click();

  await expect(localPage.getByTestId("settings-min-agreement-bytes-input")).toBeVisible({
    timeout: 30_000,
  });
  await localPage.getByTestId("settings-maxcapacity-input").fill("1000");
  await localPage.getByTestId("settings-min-agreement-bytes-input").fill("1001");

  await expect(localPage.getByTestId("settings-min-agreement-bytes-error")).toBeVisible();
  await expect(localPage.getByTestId("settings-update")).toBeDisabled();

  await localPage.getByTestId("settings-min-agreement-bytes-input").fill("1000");
  await expect(localPage.getByTestId("settings-min-agreement-bytes-error")).toBeHidden();
  await expect(localPage.getByTestId("settings-update")).toBeEnabled();
});
