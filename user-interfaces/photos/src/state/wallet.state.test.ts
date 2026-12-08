// SPDX-License-Identifier: GPL-3.0-only

import { describe, expect, it } from 'vitest'
import { firstValueFrom } from 'rxjs'
import type { WalletAccount } from '@web3-storage/wallet'
import { getSelectedAccount, selectedAccount$, setActiveAccount, ss58Prefix$, updateSs58Prefix } from './wallet.state'

const signer = { publicKey: new Uint8Array(32).fill(7) } as WalletAccount['signer']

const account: WalletAccount = {
  source: 'dev',
  address: '5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY',
  publicKey: signer.publicKey,
  name: 'Alice',
  signer,
}

describe('setActiveAccount', () => {
  it('exposes the wallet account as an injected account', async () => {
    setActiveAccount(account)
    expect(await firstValueFrom(selectedAccount$)).toEqual({
      address: account.address,
      name: 'Alice',
      txCreator: signer,
    })
  })

  it('clears the selected account on null', () => {
    setActiveAccount(account)
    setActiveAccount(null)
    expect(getSelectedAccount()).toBeUndefined()
  })
})

describe('updateSs58Prefix', () => {
  it('publishes the runtime prefix', async () => {
    updateSs58Prefix(42)
    expect(await firstValueFrom(ss58Prefix$)).toBe(42)
  })
})
