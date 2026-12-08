// SPDX-License-Identifier: Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

import { createWalletConfig } from "./config";

function stubLocalStorage(): Map<string, string> {
  const store = new Map<string, string>();
  vi.stubGlobal("localStorage", {
    getItem: (key: string) => store.get(key) ?? null,
    setItem: (key: string, value: string) => void store.set(key, value),
    removeItem: (key: string) => void store.delete(key),
  });
  return store;
}

describe("createWalletConfig", () => {
  let store: Map<string, string>;

  beforeEach(() => {
    store = stubLocalStorage();
  });

  it("configures no chains", () => {
    const config = createWalletConfig("Test App", "test.wallet.");
    expect(config.chains).toEqual([]);
    expect(config.appName).toBe("Test App");
  });

  it("uses only injected browser-extension connectors", () => {
    const config = createWalletConfig("Test App", "test.wallet.");
    expect(config.connectors.map((c) => c.id)).toEqual([
      "polkadot-js",
      "talisman",
      "subwallet-js",
      "polkagate",
      "enkrypt",
      "fearless-wallet",
      "OneKey",
    ]);
  });

  it("prefixes storage keys with the given prefix", async () => {
    const config = createWalletConfig("Test App", "test.wallet.");
    await config.storage.setItem("account", "abc");
    expect(store.get("test.wallet.account")).toBe("abc");
    expect(await config.storage.getItem("account")).toBe("abc");
  });

  it("keeps two prefixes apart", async () => {
    const a = createWalletConfig("A", "a.wallet.");
    const b = createWalletConfig("B", "b.wallet.");
    await a.storage.setItem("account", "1");
    expect(await b.storage.getItem("account")).toBeNull();
  });
});
