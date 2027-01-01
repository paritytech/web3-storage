// SPDX-License-Identifier: GPL-3.0-only

/**
 * s3-ui Playwright fixtures.
 *
 * Pre-injects the local network selection (ws://127.0.0.1:2222) and a mock
 * browser extension with Bob selected. Bob, not Alice, because the provider
 * node signs as Alice and a test signing as Alice would race with it on the
 * nonce.
 */
import { Bob } from "@web3-storage/test-helpers";
import {
  expect,
  installMockExtension,
  makeLocalPageFixture,
  savedExtensionEntry,
} from "@web3-storage/test-helpers/playwright";

export const test = makeLocalPageFixture({
  localStorage: {
    "web3-storage-selected-network": "local",
    ...savedExtensionEntry("s3-ui.wallet.", Bob.address),
  },
  beforeGoto: (page) => installMockExtension(page),
});

export { expect };
