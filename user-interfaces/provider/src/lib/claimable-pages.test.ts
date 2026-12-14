// SPDX-License-Identifier: GPL-3.0-only

import { describe, it, expect } from 'vitest'
import { collectClaimableBuckets, type ClaimablePage } from './claimable-pages'

/** A `readPage` that serves `pages` by cursor and records the cursors read. */
function reader(pages: Map<bigint | undefined, ClaimablePage>) {
  const cursors: Array<bigint | undefined> = []
  const readPage = async (startAfter: bigint | undefined): Promise<ClaimablePage> => {
    cursors.push(startAfter)
    const page = pages.get(startAfter)
    if (!page) throw new Error('no page')
    return page
  }
  return { cursors, readPage }
}

describe('collectClaimableBuckets', () => {
  it('reads every page, including an empty page before the last page', async () => {
    const { cursors, readPage } = reader(
      new Map<bigint | undefined, ClaimablePage>([
        [undefined, [[1n, 2n], 2n]],
        [2n, [[], 7n]],
        [7n, [[9n], undefined]],
      ]),
    )

    expect(await collectClaimableBuckets(readPage)).toEqual(new Set([1, 2, 9]))
    expect(cursors).toEqual([undefined, 2n, 7n])
  })

  it('rejects when a page read fails', async () => {
    const { readPage } = reader(new Map<bigint | undefined, ClaimablePage>([[undefined, [[1n], 1n]]]))

    await expect(collectClaimableBuckets(readPage)).rejects.toThrow('no page')
  })

  it('rejects when the cursor does not advance', async () => {
    const { cursors, readPage } = reader(
      new Map<bigint | undefined, ClaimablePage>([
        [undefined, [[1n], 5n]],
        [5n, [[2n], 5n]],
      ]),
    )

    await expect(collectClaimableBuckets(readPage)).rejects.toThrow('cursor')
    expect(cursors).toEqual([undefined, 5n])
  })
})
