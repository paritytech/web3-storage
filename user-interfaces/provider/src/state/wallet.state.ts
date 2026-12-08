// SPDX-License-Identifier: GPL-3.0-only

/**
 * Wallet State - active account, balance and registration status.
 *
 * Account selection (browser extensions and dev accounts) lives in
 * `@web3-storage/wallet`. The wallet provider reports the active account
 * through `setActiveAccount`.
 */

import { BehaviorSubject, combineLatest, filter, firstValueFrom, map } from 'rxjs'
import { bind } from '@react-rxjs/core'
import type { InjectedPolkadotAccount } from 'polkadot-api/pjs-signer'
import type { WalletAccount } from '@web3-storage/wallet'
import { getAccountBalance, isProviderRegistered } from '@/lib/chain-client'
import { connectionStatus$$ } from '@/state/chain.state'

export interface AccountBalance {
  free: bigint
  reserved: bigint
  frozen: bigint
}

const selectedAccountSubject = new BehaviorSubject<InjectedPolkadotAccount | undefined>(undefined)
const balancesSubject = new BehaviorSubject<Map<string, AccountBalance>>(new Map())
const registrationStatusSubject = new BehaviorSubject<Map<string, boolean>>(new Map())

export function setActiveAccount(account: WalletAccount | null): void {
  if (!account) {
    selectedAccountSubject.next(undefined)
    balancesSubject.next(new Map())
    registrationStatusSubject.next(new Map())
    return
  }
  selectedAccountSubject.next({
    address: account.address,
    name: account.name,
    txCreator: account.signer,
  })
  void loadAccountData(account.address)
}

async function loadAccountData(address: string): Promise<void> {
  await firstValueFrom(connectionStatus$$.pipe(filter((status) => status === 'connected')))
  await Promise.all([refreshBalance(address), checkRegistrationStatus(address)])
}

// ─────────────────────────────────────────────────────────────────────────────
// Balance & Registration
// ─────────────────────────────────────────────────────────────────────────────

export async function refreshBalance(address: string): Promise<void> {
  try {
    const balance = await getAccountBalance(address)
    if (balance) {
      const current = balancesSubject.getValue()
      const updated = new Map(current)
      updated.set(address, balance)
      balancesSubject.next(updated)
    }
  } catch (error) {
    console.error('Failed to fetch balance:', error)
  }
}

export async function checkRegistrationStatus(address: string): Promise<boolean> {
  try {
    const isRegistered = await isProviderRegistered(address)

    const current = registrationStatusSubject.getValue()
    const updated = new Map(current)
    updated.set(address, isRegistered)
    registrationStatusSubject.next(updated)

    return isRegistered
  } catch (error) {
    console.error('Failed to check registration status:', error)
    return false
  }
}

export function markAsRegistered(address: string): void {
  const current = registrationStatusSubject.getValue()
  const updated = new Map(current)
  updated.set(address, true)
  registrationStatusSubject.next(updated)
}

// ─────────────────────────────────────────────────────────────────────────────
// Derived State
// ─────────────────────────────────────────────────────────────────────────────

const selectedBalance$ = combineLatest([balancesSubject, selectedAccountSubject]).pipe(
  map(([balances, account]) => (account ? balances.get(account.address) : null) || null)
)

const isSelectedRegistered$ = combineLatest([
  registrationStatusSubject,
  selectedAccountSubject,
]).pipe(map(([status, account]) => (account ? status.get(account.address) ?? null : null)))

// ─────────────────────────────────────────────────────────────────────────────
// React Hooks
// ─────────────────────────────────────────────────────────────────────────────

export const [useSelectedAccount] = bind(selectedAccountSubject, undefined)
export const [useSelectedBalance] = bind(selectedBalance$, null)
export const [useIsSelectedRegistered] = bind(isSelectedRegistered$, null)

export const [useAccountBalance] = bind(
  (address: string) => balancesSubject.pipe(map((balances) => balances.get(address) || null)),
  null
)

export const [useIsRegistered] = bind(
  (address: string) =>
    registrationStatusSubject.pipe(map((status) => status.get(address) ?? null)),
  null
)

// ─────────────────────────────────────────────────────────────────────────────
// Utilities
// ─────────────────────────────────────────────────────────────────────────────

export function getSelectedAddress(): string | null {
  return selectedAccountSubject.getValue()?.address ?? null
}

export function getSelectedAccount(): InjectedPolkadotAccount | undefined {
  return selectedAccountSubject.getValue()
}

export const selectedAccount$ = selectedAccountSubject.asObservable()
