// SPDX-License-Identifier: Apache-2.0

import type { Page } from "@playwright/test";

export interface MockExtensionAccount {
  address: string;
  name: string;
  type?: "sr25519";
}

export interface MockExtensionOptions {
  id?: string;
  accounts: MockExtensionAccount[];
}

export async function installMockExtension(
  page: Page,
  opts: MockExtensionOptions,
): Promise<void> {
  await page.addInitScript(
    ({ id, accounts }) => {
      const w = window as unknown as { injectedWeb3?: Record<string, unknown> };
      w.injectedWeb3 = w.injectedWeb3 ?? {};
      w.injectedWeb3[id] = {
        version: "0.0.0-mock",
        enable: async () => ({
          accounts: {
            get: async () => accounts,
            subscribe: () => () => {},
          },
          signer: {
            signPayload: async () => ({ id: 1, signature: "0x00" }),
            signRaw: async () => ({ id: 1, signature: "0x00" }),
          },
        }),
      };
    },
    {
      id: opts.id ?? "polkadot-js",
      accounts: opts.accounts.map((a) => ({ ...a, type: a.type ?? "sr25519" })),
    },
  );
}
