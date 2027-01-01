// SPDX-License-Identifier: GPL-3.0-only

import { beforeEach, describe, expect, it, vi } from 'vitest'

const providerAgreements = vi.fn()
const getFinalizedBlock = vi.fn()

vi.mock('@web3-storage/chain-client', () => ({
  clientReady$: {},
  connectToChain: vi.fn(),
  disconnectChain: vi.fn(),
  getClient: vi.fn(),
  requireApi: () => ({ apis: { StorageProviderApi: { provider_agreements: providerAgreements } } }),
  requireClient: () => ({ getFinalizedBlock }),
  subscribeToBlocks: vi.fn(),
}))

const { getProviderAgreements } = await import('./chain-client')

const PROVIDER = '5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY'

function agreement(bucketId: bigint) {
  return {
    bucket_id: bucketId,
    owner: new Uint8Array(32).fill(1),
    provider: new Uint8Array(32).fill(2),
    max_bytes: 1000n,
    payment_locked: 5n,
    price_per_byte: 2n,
    started_at: 10,
    expires_at: 0,
    extensions_blocked: false,
    role: { type: 'Primary' },
  }
}

describe('getProviderAgreements', () => {
  beforeEach(() => {
    providerAgreements.mockReset()
    getFinalizedBlock.mockResolvedValue({ hash: '0xabc' })
  })

  it('reads every page at one finalized block, using the last bucket id as cursor', async () => {
    const full = Array.from({ length: 256 }, (_, i) => agreement(BigInt(i)))
    providerAgreements.mockResolvedValueOnce(full).mockResolvedValueOnce([agreement(300n)])

    const out = await getProviderAgreements(PROVIDER)

    expect(out).toHaveLength(257)
    expect(out[256].bucketId).toBe(300)
    expect(providerAgreements.mock.calls).toEqual([
      [PROVIDER, undefined, 256, { at: '0xabc' }],
      [PROVIDER, 255n, 256, { at: '0xabc' }],
    ])
    expect(getFinalizedBlock).toHaveBeenCalledTimes(1)
  })

  it('stops after a short first page', async () => {
    providerAgreements.mockResolvedValueOnce([agreement(7n)])
    const out = await getProviderAgreements(PROVIDER)
    expect(out.map((a) => a.bucketId)).toEqual([7])
    expect(providerAgreements).toHaveBeenCalledTimes(1)
  })
})
