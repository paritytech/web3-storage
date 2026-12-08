// SPDX-License-Identifier: GPL-3.0-only

/**
 * Wallet State - active account.
 *
 * Account selection (browser extensions and dev accounts) lives in
 * `@web3-storage/wallet`. The wallet provider reports the active account
 * through `setActiveAccount`, which feeds the signer streams below.
 */

import { BehaviorSubject, combineLatest, map } from "rxjs";
import { bind } from "@react-rxjs/core";
import { getApi } from "@/state/chain.state";
import type { ChainSigner, Keypair } from "@web3-storage/sdk";
import type { WalletAccount } from "@web3-storage/wallet";

export type Signer = ChainSigner["signer"];

export interface AccountBalance {
  free: bigint;
  reserved: bigint;
}

const signer$ = new BehaviorSubject<Signer | null>(null);
const signerAddress$ = new BehaviorSubject<string | null>(null);
const signerName$ = new BehaviorSubject<string | null>(null);
const keypair$ = new BehaviorSubject<Keypair | null>(null);
const balance$ = new BehaviorSubject<AccountBalance | null>(null);

export const [useSignerAddress] = bind(signerAddress$, null);
export const [useSignerName] = bind(signerName$, null);
export const [useBalance] = bind(balance$, null);

export const [useHasSigner] = bind(
  signerAddress$.pipe(map((a) => a !== null)),
  false,
);

export function setActiveAccount(account: WalletAccount | null): void {
  if (!account) {
    keypair$.next(null);
    signer$.next(null);
    signerAddress$.next(null);
    signerName$.next(null);
    balance$.next(null);
    return;
  }
  keypair$.next(account.keypair ?? null);
  signer$.next(account.signer);
  signerAddress$.next(account.address);
  signerName$.next(account.name ?? null);
  void refreshBalance();
}

export async function refreshBalance(): Promise<void> {
  const api = getApi();
  const address = signerAddress$.getValue();
  if (!api || !address) return;

  try {
    const account = await api.query.System.Account.getValue(address);
    balance$.next({ free: account.data.free, reserved: account.data.reserved });
  } catch {
    /* leave previous balance in place on transient failure */
  }
}

export function getSigner(): Signer | null {
  return signer$.getValue();
}

export function getSignerAddress(): string | null {
  return signerAddress$.getValue();
}

export const signer$$ = signer$.asObservable();
export const keypair$$ = keypair$.asObservable();
export const signerAddress$$ = signerAddress$.asObservable();

export const signerInfo$ = combineLatest([signerAddress$, signerName$]).pipe(
  map(([address, name]) => ({ address, name })),
);
