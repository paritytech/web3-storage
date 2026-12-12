// SPDX-License-Identifier: GPL-3.0-only

/** One page of claimable bucket ids and the cursor of the next page. */
export type ClaimablePage = [buckets: bigint[], next: bigint | undefined]

/**
 * Read every page with `readPage`, starting with no cursor, until a page
 * returns no next cursor. Returns the bucket ids of all pages.
 *
 * Throws when a next page starts at the cursor of the current page: the pages
 * would repeat without an end.
 */
export async function collectClaimableBuckets(
  readPage: (startAfter: bigint | undefined) => Promise<ClaimablePage>,
): Promise<Set<number>> {
  const claimable = new Set<number>()
  let startAfter: bigint | undefined
  for (;;) {
    const [buckets, next] = await readPage(startAfter)
    for (const bucketId of buckets) claimable.add(Number(bucketId))
    if (next === undefined) return claimable
    if (next === startAfter) {
      throw new Error('claimable_agreements: the next page starts at the cursor of the current page')
    }
    startAfter = next
  }
}
