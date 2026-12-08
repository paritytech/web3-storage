// SPDX-License-Identifier: GPL-3.0-only

/**
 * s3-ui Playwright fixtures.
 *
 * Pre-injects the local network selection (ws://127.0.0.1:2222) and the
 * `Bob` dev account. Bob, not Alice, because the provider node signs as
 * Alice and a test signing as Alice would race with it on the nonce.
 */
import { makeLocalPageFixture, expect } from "@web3-storage/test-helpers/playwright";

export const test = makeLocalPageFixture({
  localStorage: {
    "web3-storage-selected-network": "local",
    "s3-ui.wallet.dev-account": "Bob",
  },
});

export { expect };
