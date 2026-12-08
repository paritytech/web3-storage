// SPDX-License-Identifier: Apache-2.0

import { ss58Address, ss58Decode } from "@polkadot-labs/hdkd-helpers";
import type { InjectedPolkadotAccount } from "polkadot-api/pjs-signer";

import type { WalletAccount } from "./types";

// Extensions add their `window.injectedWeb3` entry from a content script,
// which can run after the app script. The earlier provider code waited a fixed
// 200 ms; 1000 ms also covers slower extensions. The wallet button shows
// "Connect Wallet" while the wait runs.
export const EXTENSION_INJECT_TIMEOUT_MS = 1000;
export const EXTENSION_INJECT_POLL_MS = 100;

export interface ExtensionSelection {
  extensionId: string;
  address: string;
}

const EXTENSION_LABELS: Record<string, string> = {
  "polkadot-js": "Polkadot.js",
  talisman: "Talisman",
  "subwallet-js": "SubWallet",
  polkagate: "PolkaGate",
  enkrypt: "Enkrypt",
  "fearless-wallet": "Fearless",
  OneKey: "OneKey",
};

export function extensionLabel(extensionId: string): string {
  return EXTENSION_LABELS[extensionId] ?? extensionId;
}

export function loadExtensionSelection(key: string): ExtensionSelection | null {
  const stored = globalThis.localStorage?.getItem(key);
  if (!stored) return null;
  try {
    const parsed: unknown = JSON.parse(stored);
    if (
      typeof parsed === "object" &&
      parsed !== null &&
      "extensionId" in parsed &&
      "address" in parsed &&
      typeof parsed.extensionId === "string" &&
      typeof parsed.address === "string"
    ) {
      return { extensionId: parsed.extensionId, address: parsed.address };
    }
  } catch {
    return null;
  }
  return null;
}

export function saveExtensionSelection(
  key: string,
  selection: ExtensionSelection | null,
): void {
  if (selection === null) {
    globalThis.localStorage?.removeItem(key);
  } else {
    globalThis.localStorage?.setItem(key, JSON.stringify(selection));
  }
}

function isInjected(extensionId: string): boolean {
  return (
    typeof window !== "undefined" &&
    window.injectedWeb3 !== undefined &&
    extensionId in window.injectedWeb3
  );
}

export async function waitForExtension(
  extensionId: string,
  timeoutMs = EXTENSION_INJECT_TIMEOUT_MS,
  pollMs = EXTENSION_INJECT_POLL_MS,
): Promise<boolean> {
  for (let waited = 0; ; waited += pollMs) {
    if (isInjected(extensionId)) return true;
    if (waited >= timeoutMs) return false;
    await new Promise((resolve) => setTimeout(resolve, pollMs));
  }
}

export function supportedAccounts(
  accounts: InjectedPolkadotAccount[],
): InjectedPolkadotAccount[] {
  return accounts.filter((account) => {
    const type: string | undefined = account.type;
    return type !== "ethereum";
  });
}

function sameBytes(a: Uint8Array, b: Uint8Array): boolean {
  return a.length === b.length && a.every((byte, i) => byte === b[i]);
}

export function findAccount(
  accounts: InjectedPolkadotAccount[],
  address: string | null,
): InjectedPolkadotAccount | undefined {
  if (address === null) return undefined;
  let target: Uint8Array;
  try {
    [target] = ss58Decode(address);
  } catch {
    return undefined;
  }
  return accounts.find((account) =>
    sameBytes(ss58Decode(account.address)[0], target),
  );
}

export function toWalletAccount(
  account: InjectedPolkadotAccount,
  extensionId: string,
  ss58Prefix?: number,
): WalletAccount {
  const [publicKey] = ss58Decode(account.address);
  return {
    source: "extension",
    address:
      ss58Prefix === undefined
        ? account.address
        : ss58Address(publicKey, ss58Prefix),
    publicKey,
    name: account.name,
    walletId: extensionId,
    signer: account.txCreator,
  };
}
