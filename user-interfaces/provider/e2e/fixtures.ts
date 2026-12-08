// SPDX-License-Identifier: GPL-3.0-only

import { makeLocalPageFixture, expect } from "@web3-storage/test-helpers/playwright";

export const test = makeLocalPageFixture({
  localStorage: {
    "web3-storage-selected-network": "local",
    // Pre-select Eve as the active account so specs can assume she's
    // signed in. globalSetup pre-registers Eve as a provider; specs that
    // need a different account (e.g. the wizard test using Ferdie) switch
    // explicitly via the wallet menu.
    "provider-dashboard.wallet.dev-account": "Eve",
  },
});

export { expect };
