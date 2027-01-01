// SPDX-License-Identifier: GPL-3.0-only

/**
 * Wallet State - active account and SS58 prefix.
 *
 * `@web3-storage/wallet` implements account selection (browser extensions).
 * The wallet provider reports the active account through `setActiveAccount`.
 */

import { BehaviorSubject } from 'rxjs'
import { bind } from '@react-rxjs/core'
import type { InjectedPolkadotAccount } from 'polkadot-api/pjs-signer'
import type { WalletAccount } from '@web3-storage/wallet'
import { setSs58Prefix } from '@web3-storage/papi'

const selectedAccountSubject = new BehaviorSubject<InjectedPolkadotAccount | undefined>(undefined)
const ss58PrefixSubject = new BehaviorSubject<number | undefined>(undefined)

export const selectedAccount$ = selectedAccountSubject.asObservable()
export const ss58Prefix$ = ss58PrefixSubject.asObservable()

export function setActiveAccount(account: WalletAccount | null): void {
  selectedAccountSubject.next(
    account
      ? { address: account.address, name: account.name, txCreator: account.signer }
      : undefined,
  )
}

export function getSelectedAccount(): InjectedPolkadotAccount | undefined {
  return selectedAccountSubject.getValue()
}

/** Called from chain.state after the chain connects. */
export function updateSs58Prefix(prefix: number): void {
  setSs58Prefix(prefix)
  ss58PrefixSubject.next(prefix)
}

export const [useSelectedAccount] = bind(selectedAccountSubject, undefined)
export const [useSs58Prefix] = bind(ss58PrefixSubject, undefined)
