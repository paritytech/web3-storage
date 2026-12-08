// @vitest-environment jsdom
// SPDX-License-Identifier: Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ss58Address } from "@polkadot-labs/hdkd-helpers";
import type { InjectedPolkadotAccount } from "polkadot-api/pjs-signer";
import { makeSigner } from "@web3-storage/sdk";

import {
  extensionLabel,
  findAccount,
  loadExtensionSelection,
  saveExtensionSelection,
  supportedAccounts,
  toWalletAccount,
  waitForExtension,
} from "./extensions";

const alice = makeSigner("//Alice");
const bob = makeSigner("//Bob");

function injected(
  publicKey: Uint8Array,
  prefix: number,
  type: string = "sr25519",
  name?: string,
): InjectedPolkadotAccount {
  return {
    address: ss58Address(publicKey, prefix),
    name,
    type: type as InjectedPolkadotAccount["type"],
    txCreator: alice.signer,
  } as InjectedPolkadotAccount;
}

describe("extension selection storage", () => {
  beforeEach(() => localStorage.clear());

  it("round-trips the selection", () => {
    saveExtensionSelection("k", { extensionId: "talisman", address: "5abc" });
    expect(loadExtensionSelection("k")).toEqual({
      extensionId: "talisman",
      address: "5abc",
    });
  });

  it("clears the selection with null", () => {
    saveExtensionSelection("k", { extensionId: "talisman", address: "5abc" });
    saveExtensionSelection("k", null);
    expect(localStorage.getItem("k")).toBeNull();
    expect(loadExtensionSelection("k")).toBeNull();
  });

  it("loads malformed values as null", () => {
    localStorage.setItem("k", "{not json");
    expect(loadExtensionSelection("k")).toBeNull();
    localStorage.setItem("k", JSON.stringify({ extensionId: 1 }));
    expect(loadExtensionSelection("k")).toBeNull();
    localStorage.setItem("k", JSON.stringify(null));
    expect(loadExtensionSelection("k")).toBeNull();
  });
});

describe("waitForExtension", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    delete (window as unknown as { injectedWeb3?: unknown }).injectedWeb3;
  });

  afterEach(() => {
    vi.useRealTimers();
    delete (window as unknown as { injectedWeb3?: unknown }).injectedWeb3;
  });

  it("resolves true when the extension appears within the timeout", async () => {
    const result = waitForExtension("talisman", 1000, 100);
    await vi.advanceTimersByTimeAsync(300);
    (window as unknown as { injectedWeb3: unknown }).injectedWeb3 = {
      talisman: {},
    };
    await vi.advanceTimersByTimeAsync(100);
    await expect(result).resolves.toBe(true);
  });

  it("resolves true at once when the extension exists", async () => {
    (window as unknown as { injectedWeb3: unknown }).injectedWeb3 = {
      talisman: {},
    };
    await expect(waitForExtension("talisman", 1000, 100)).resolves.toBe(true);
  });

  it("resolves false after the timeout", async () => {
    const result = waitForExtension("talisman", 1000, 100);
    await vi.advanceTimersByTimeAsync(1100);
    await expect(result).resolves.toBe(false);
  });
});

describe("accounts", () => {
  it("drops ethereum accounts", () => {
    const sr = injected(alice.publicKey, 42);
    const eth = injected(bob.publicKey, 42, "ethereum");
    expect(supportedAccounts([sr, eth])).toEqual([sr]);
  });

  it("finds an account by public key across SS58 prefixes", () => {
    const accounts = [
      injected(alice.publicKey, 0),
      injected(bob.publicKey, 0),
    ];
    expect(findAccount(accounts, ss58Address(bob.publicKey, 42))).toBe(
      accounts[1],
    );
  });

  it("finds nothing for a missing or null address", () => {
    const accounts = [injected(alice.publicKey, 0)];
    expect(findAccount(accounts, ss58Address(bob.publicKey, 42))).toBe(
      undefined,
    );
    expect(findAccount(accounts, null)).toBe(undefined);
  });

  it("maps an injected account to a wallet account", () => {
    const account = injected(alice.publicKey, 0, "sr25519", "Extension Alice");
    const wallet = toWalletAccount(account, "polkadot-js", 42);
    expect(wallet.source).toBe("extension");
    expect(wallet.walletId).toBe("polkadot-js");
    expect(wallet.name).toBe("Extension Alice");
    expect(wallet.publicKey).toEqual(alice.publicKey);
    expect(wallet.address).toBe(ss58Address(alice.publicKey, 42));
    expect(wallet.signer).toBe(account.txCreator);
  });

  it("keeps the extension address without an SS58 prefix", () => {
    const account = injected(alice.publicKey, 0);
    expect(toWalletAccount(account, "polkadot-js").address).toBe(
      account.address,
    );
  });
});

describe("extensionLabel", () => {
  it("names known extensions and falls back to the id", () => {
    expect(extensionLabel("polkadot-js")).toBe("Polkadot.js");
    expect(extensionLabel("unknown-wallet")).toBe("unknown-wallet");
  });
});
