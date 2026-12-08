// SPDX-License-Identifier: GPL-3.0-only

import { Eve } from "@web3-storage/test-helpers";
import {
  expect,
  installMockExtension,
  makeLocalPageFixture,
  savedExtensionEntry,
} from "@web3-storage/test-helpers/playwright";

export const test = makeLocalPageFixture({
  localStorage: {
    "web3-storage-selected-network": "local",
    // Pre-select Eve as the active account so specs can assume she's
    // signed in. globalSetup pre-registers Eve as a provider; specs that
    // need a different account (e.g. the wizard test using Ferdie) switch
    // explicitly via the wallet menu.
    ...savedExtensionEntry("provider-dashboard.wallet.", Eve.address),
  },
  beforeGoto: (page) => installMockExtension(page),
});

export { expect };
