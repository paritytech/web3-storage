// SPDX-License-Identifier: Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { ss58Address, ss58Decode } from "@polkadot-labs/hdkd-helpers";
import { makeSigner } from "@web3-storage/sdk";

import {
  devAccountFromName,
  devAccountFromSeed,
  loadDevSelection,
  saveDevSelection,
} from "./dev-accounts";

describe("dev accounts", () => {
  it("matches makeSigner for a named account", () => {
    const account = devAccountFromName("Alice");
    const signer = makeSigner("//Alice");
    expect(account.source).toBe("dev");
    expect(account.name).toBe("Alice");
    expect(account.address).toBe(signer.address);
    expect(account.publicKey).toEqual(signer.publicKey);
    expect(account.keypair?.publicKey).toEqual(signer.publicKey);
    expect(account.signer.publicKey).toEqual(signer.publicKey);
  });

  it("matches makeSigner for a custom seed", () => {
    const account = devAccountFromSeed("//Bob//stash");
    const signer = makeSigner("//Bob//stash");
    expect(account.address).toBe(signer.address);
    expect(account.publicKey).toEqual(signer.publicKey);
  });

  it("re-encodes the address with the given ss58 prefix", () => {
    const account = devAccountFromName("Charlie", 42);
    expect(account.address).toBe(ss58Address(account.publicKey, 42));
    const [decoded] = ss58Decode(account.address);
    expect(decoded).toEqual(account.publicKey);
    expect(devAccountFromName("Charlie", 0).address).not.toBe(account.address);
  });
});

describe("dev selection storage", () => {
  beforeEach(() => {
    const store = new Map<string, string>();
    vi.stubGlobal("localStorage", {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => void store.set(key, value),
      removeItem: (key: string) => void store.delete(key),
    });
  });

  it("round-trips a selection", () => {
    expect(loadDevSelection("k")).toBeNull();
    saveDevSelection("k", "Eve");
    expect(loadDevSelection("k")).toBe("Eve");
    saveDevSelection("k", null);
    expect(loadDevSelection("k")).toBeNull();
  });

  it("ignores unknown names", () => {
    localStorage.setItem("k", "Mallory");
    expect(loadDevSelection("k")).toBeNull();
  });
});
