// SPDX-License-Identifier: Apache-2.0

import { ss58Address } from "@polkadot-labs/hdkd-helpers";
import {
  makeSigner,
  type ChainSigner,
  type DevAccountName,
} from "@web3-storage/sdk";

import type { WalletAccount } from "./types";

const DEV_ACCOUNT_NAMES: readonly DevAccountName[] = [
  "Alice",
  "Bob",
  "Charlie",
  "Dave",
  "Eve",
  "Ferdie",
];

function toWalletAccount(
  signer: ChainSigner,
  name: string,
  ss58Prefix?: number,
): WalletAccount {
  return {
    source: "dev",
    address:
      ss58Prefix === undefined
        ? signer.address
        : ss58Address(signer.publicKey, ss58Prefix),
    publicKey: signer.publicKey,
    name,
    signer: signer.signer,
    keypair: signer.keypair,
  };
}

export function devAccountFromName(
  name: DevAccountName,
  ss58Prefix?: number,
): WalletAccount {
  return toWalletAccount(makeSigner(`//${name}`), name, ss58Prefix);
}

export function devAccountFromSeed(
  seed: string,
  ss58Prefix?: number,
): WalletAccount {
  return toWalletAccount(makeSigner(seed), "Custom", ss58Prefix);
}

export function loadDevSelection(key: string): DevAccountName | null {
  const stored = globalThis.localStorage?.getItem(key);
  return DEV_ACCOUNT_NAMES.find((name) => name === stored) ?? null;
}

export function saveDevSelection(
  key: string,
  name: DevAccountName | null,
): void {
  if (name === null) {
    globalThis.localStorage?.removeItem(key);
  } else {
    globalThis.localStorage?.setItem(key, name);
  }
}
