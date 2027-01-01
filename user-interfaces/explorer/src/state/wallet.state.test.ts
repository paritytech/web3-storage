// SPDX-License-Identifier: GPL-3.0-only

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { firstValueFrom } from 'rxjs'
import { myAddresses$$, restoreWalletConnection, walletMode$ } from './wallet.state'

describe('restoreWalletConnection', () => {
  let storage: Map<string, string>

  beforeEach(() => {
    storage = new Map()
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => storage.set(key, value),
      removeItem: (key: string) => storage.delete(key),
    })
  })

  afterEach(() => {
    vi.unstubAllGlobals()
  })

  it('connects no wallet for a saved dev mode', async () => {
    storage.set('explorer-wallet-mode', 'dev')
    await restoreWalletConnection()
    expect(await firstValueFrom(walletMode$)).toBe('none')
    expect(await firstValueFrom(myAddresses$$)).toEqual([])
  })
})
