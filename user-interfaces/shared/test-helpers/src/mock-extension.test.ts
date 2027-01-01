// SPDX-License-Identifier: Apache-2.0

import { describe, expect, it, vi } from "vitest";
import type { Page } from "@playwright/test";
import { sr25519 } from "@polkadot-labs/hdkd-helpers";
import { Binary } from "polkadot-api";
import { loadExtensionSelection } from "../../wallet/src/extensions";
import { MOCK_EXTENSION_ID, installMockExtension, savedExtensionEntry } from "./mock-extension";
import { Bob, Dave } from "./signers";

type NodeFunction = (...args: string[]) => Promise<string> | string;

interface InjectedAccount {
  address: string;
  name: string;
  type: string;
}

async function install(opts?: Parameters<typeof installMockExtension>[1]) {
  const exposed = new Map<string, NodeFunction>();
  let initArgs: { id: string; accounts: InjectedAccount[]; signRawName: string } | undefined;
  const target = {
    exposeFunction: vi.fn(async (name: string, fn: NodeFunction) => {
      exposed.set(name, fn);
    }),
    addInitScript: vi.fn(async (_script: unknown, args: typeof initArgs) => {
      initArgs = args;
    }),
  };
  await installMockExtension(target as unknown as Page, opts);
  return { exposed, initArgs: initArgs! };
}

const encoder = new TextEncoder();

describe("installMockExtension", () => {
  it("lists the six dev signers by default", async () => {
    const { initArgs } = await install();
    expect(initArgs.id).toBe(MOCK_EXTENSION_ID);
    expect(initArgs.accounts.map((a) => a.name)).toEqual([
      "Alice",
      "Bob",
      "Charlie",
      "Dave",
      "Eve",
      "Ferdie",
    ]);
    expect(initArgs.accounts[1]).toEqual({ address: Bob.address, name: "Bob", type: "sr25519" });
  });

  it("signRaw signs the <Bytes>-wrapped payload with the account key", async () => {
    const { exposed, initArgs } = await install();
    const message = encoder.encode("web3storage:GET:1:1700000000");
    const signature = await exposed.get(initArgs.signRawName)!(
      Bob.address,
      Binary.toHex(message),
    );
    const wrapped = encoder.encode(`<Bytes>web3storage:GET:1:1700000000</Bytes>`);
    const sig = Binary.fromHex(signature);
    expect(sr25519.verify(sig, wrapped, Bob.publicKey)).toBe(true);
    expect(sr25519.verify(sig, message, Bob.publicKey)).toBe(false);
  });

  it("signRaw does not wrap a payload that is already wrapped", async () => {
    const { exposed, initArgs } = await install();
    const wrapped = encoder.encode("<Bytes>hello</Bytes>");
    const signature = await exposed.get(initArgs.signRawName)!(
      Dave.address,
      Binary.toHex(wrapped),
    );
    expect(sr25519.verify(Binary.fromHex(signature), wrapped, Dave.publicKey)).toBe(true);
  });

  it("signRaw rejects an address without a dev key", async () => {
    const { exposed, initArgs } = await install();
    const unknown = "5C4hrfjw9DjXZTzV3MwzrrAr9P1MJhSrvWGWqi1eSuyUpnhM";
    expect(() => exposed.get(initArgs.signRawName)!(unknown, "0x00")).toThrow(/no dev key/);
  });
});

describe("savedExtensionEntry", () => {
  it("writes the entry the wallet restores", () => {
    const entry = savedExtensionEntry("drive-ui.wallet.", Bob.address);
    const storage = new Map(Object.entries(entry));
    vi.stubGlobal("localStorage", { getItem: (k: string) => storage.get(k) ?? null });
    try {
      expect(loadExtensionSelection("drive-ui.wallet.extension")).toEqual({
        extensionId: MOCK_EXTENSION_ID,
        address: Bob.address,
      });
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
