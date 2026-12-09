// SPDX-License-Identifier: Apache-2.0

import type { BrowserContext, Page } from "@playwright/test";
import { ss58Decode } from "@polkadot-labs/hdkd-helpers";
import { Binary } from "polkadot-api";
import { getClient } from "./chain-api";
import { devSigners, type DevSigner } from "./signers";

export interface MockExtensionAccount {
  address: string;
  name: string;
  type?: "sr25519";
}

export interface MockExtensionOptions {
  id?: string;
  accounts?: MockExtensionAccount[];
}

export const MOCK_EXTENSION_ID = "polkadot-js";

const BYTES_PREFIX = "<Bytes>";
const BYTES_SUFFIX = "</Bytes>";

function devAccounts(): MockExtensionAccount[] {
  return Object.values(devSigners).map((signer) => ({
    address: signer.address,
    name: signer.name,
  }));
}

function devSignerFor(address: string): DevSigner {
  const [publicKey] = ss58Decode(address);
  const signer = Object.values(devSigners).find(
    (candidate) =>
      candidate.publicKey.length === publicKey.length &&
      candidate.publicKey.every((byte, i) => byte === publicKey[i]),
  );
  if (!signer) {
    throw new Error(`The mock extension has no dev key for ${address}`);
  }
  return signer;
}

function wrapBytes(data: Uint8Array): Uint8Array {
  const text = new TextDecoder().decode(data);
  if (text.startsWith(BYTES_PREFIX) && text.endsWith(BYTES_SUFFIX)) return data;
  const encoder = new TextEncoder();
  return new Uint8Array([
    ...encoder.encode(BYTES_PREFIX),
    ...data,
    ...encoder.encode(BYTES_SUFFIX),
  ]);
}

async function signTransaction(address: string, callData: string): Promise<string> {
  const signer = devSignerFor(address);
  const tx = await getClient()
    .getUnsafeApi()
    .txFromCallData(Binary.fromHex(callData));
  return Binary.toHex(await tx.create(signer.signer));
}

function signRaw(address: string, data: string): string {
  const { keypair } = devSignerFor(address);
  if (!keypair) {
    throw new Error(`The dev signer for ${address} has no keypair`);
  }
  return Binary.toHex(keypair.sign(wrapBytes(Binary.fromHex(data))));
}

export async function installMockExtension(
  target: Page | BrowserContext,
  opts: MockExtensionOptions = {},
): Promise<void> {
  const id = opts.id ?? MOCK_EXTENSION_ID;
  const signTransactionName = `__mockExtension_${id}_signTransaction`;
  const signRawName = `__mockExtension_${id}_signRaw`;
  await target.exposeFunction(signTransactionName, signTransaction);
  await target.exposeFunction(signRawName, signRaw);
  await target.addInitScript(
    ({ id, accounts, signTransactionName, signRawName }) => {
      const w = window as unknown as Record<string, unknown> & {
        injectedWeb3?: Record<string, unknown>;
      };
      const callNode = (name: string, ...args: string[]) =>
        (w[name] as (...args: string[]) => Promise<string>)(...args);
      w.injectedWeb3 = w.injectedWeb3 ?? {};
      w.injectedWeb3[id] = {
        version: "0.0.0-mock",
        enable: async () => ({
          accounts: {
            get: async () => accounts,
            subscribe: () => () => {},
          },
          signer: {
            signPayload: async (payload: { address: string; method: string }) => ({
              id: 1,
              signature: "0x",
              signedTransaction: await callNode(signTransactionName, payload.address, payload.method),
            }),
            signRaw: async (payload: { address: string; data: string }) => ({
              id: 1,
              signature: await callNode(signRawName, payload.address, payload.data),
            }),
          },
        }),
      };
    },
    {
      id,
      accounts: (opts.accounts ?? devAccounts()).map((a) => ({
        ...a,
        type: a.type ?? "sr25519",
      })),
      signTransactionName,
      signRawName,
    },
  );
}

export function savedExtensionEntry(
  storageKeyPrefix: string,
  address: string,
  extensionId: string = MOCK_EXTENSION_ID,
): Record<string, string> {
  return {
    [`${storageKeyPrefix}extension`]: JSON.stringify({ extensionId, address }),
  };
}
