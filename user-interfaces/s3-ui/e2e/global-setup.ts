// SPDX-License-Identifier: GPL-3.0-only

/**
 * Playwright globalSetup - runs once before any spec.
 *
 * Leaves Alice (the provider node's account) as the only registered
 * provider, so agreement requests from the tests go to a provider that
 * accepts them.
 */
import {
  Alice,
  cleanProviderRegistry,
  registerProviderViaApi,
  disconnectApi,
} from "@web3-storage/test-helpers";

export default async function globalSetup() {
  await cleanProviderRegistry([Alice]);
  await registerProviderViaApi(Alice);
  disconnectApi();
}
