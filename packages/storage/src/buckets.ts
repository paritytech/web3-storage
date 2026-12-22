// SPDX-License-Identifier: Apache-2.0

/**
 * Layer 0 bucket reads. The chain stores no name and no type for a bucket,
 * so a drive and an S3 bucket are both identified by the bucket id only.
 */

import { BlockNotPinnedError, type PolkadotClient } from "polkadot-api";

import type { ParachainApi } from "./address.js";
import type { Visibility } from "./pallets/storage-provider.js";
import { resolveBucketProviders, type PrimaryProviderInfo } from "./provider-url.js";

export type MemberRole = "Admin" | "Writer" | "Reader";

export interface BucketMember {
  account: string;
  role: MemberRole;
}

export interface BucketInfo {
  bucketId: bigint;
  members: BucketMember[];
  visibility: Visibility;
  /** True once an admin froze the bucket (no further deletes). */
  frozen: boolean;
  /** Primary providers of the bucket. */
  providerInfo: PrimaryProviderInfo[];
  /** Largest `max_bytes` across the primary agreements; 0n with no agreement. */
  maxCapacity: bigint;
  /** Latest `expires_at` (anchor block) across the primary agreements; null with no agreement. */
  expiresAt: number | null;
}

function toRole(role: { type?: string } | string | undefined): MemberRole {
  const type = typeof role === "string" ? role : role?.type;
  return type === "Admin" || type === "Writer" ? type : "Reader";
}

/** Page size requested from the `bucket_members` runtime API. The runtime can return fewer. */
const MEMBERS_PAGE_LIMIT = 256;

/**
 * Members of `bucketId` and their roles, paged through `bucket_members` until
 * an empty page. `opts.memberCount` (the bucket's `member_count` at the block
 * of the pages) saves the request for that empty page. Throws if a page ends
 * at the cursor it started after.
 */
export async function getBucketMembers(
  api: ParachainApi,
  bucketId: bigint,
  opts: { at: string; signal?: AbortSignal; memberCount?: number } = { at: "finalized" },
): Promise<BucketMember[]> {
  const { memberCount, ...readOpts } = opts;
  const members: BucketMember[] = [];
  let startAfter: string | undefined;
  for (;;) {
    const page = await api.apis.StorageProviderApi.bucket_members(
      bucketId,
      startAfter,
      MEMBERS_PAGE_LIMIT,
      readOpts,
    );
    const last = page[page.length - 1];
    if (!last) return members;
    if (last[0] === startAfter) {
      throw new Error(`bucket_members repeated the page after ${startAfter} for bucket ${bucketId}`);
    }
    for (const [account, role] of page) members.push({ account, role: toRole(role) });
    if (members.length === memberCount) return members;
    startAfter = last[0];
  }
}

/** True when `at` is a block hash, false for the `"best"` and `"finalized"` views. */
function isBlockHash(at: string): boolean {
  return at.startsWith("0x");
}

/**
 * Read the given buckets in one batched query per storage map, plus the paged
 * `bucket_members` runtime API per bucket. Returns an array aligned with
 * `bucketIds`; an entry is null when the bucket does not exist.
 *
 * With a block hash in `readOpts.at` every value is from that block (see
 * {@link readAtOneBlock}). With `"best"` or `"finalized"` each request reads
 * the view's current block, so the values can be from different blocks; the
 * member pages are then read to an empty page, because `member_count` can be
 * from an older block than the pages.
 */
export async function getBucketInfos(
  api: ParachainApi,
  bucketIds: bigint[],
  readOpts: { at: string } = { at: "finalized" },
): Promise<(BucketInfo | null)[]> {
  if (bucketIds.length === 0) return [];
  const buckets = await api.query.StorageProvider.Buckets.getValues(
    bucketIds.map((id) => [id] as const),
    readOpts,
  );

  const agreementKeys = buckets.flatMap((bucket, i) =>
    (bucket?.primary_providers ?? []).map(
      (provider): [bigint, typeof provider] => [bucketIds[i]!, provider],
    ),
  );
  const [agreements, providersByBucket, members] = await Promise.all([
    api.query.StorageProvider.StorageAgreements.getValues(agreementKeys, readOpts),
    resolveBucketProviders(api, buckets, readOpts),
    Promise.all(
      buckets.map((bucket, i) =>
        bucket
          ? getBucketMembers(api, bucketIds[i]!, {
              ...readOpts,
              memberCount: isBlockHash(readOpts.at) ? bucket.member_count : undefined,
            })
          : Promise.resolve([]),
      ),
    ),
  ]);
  const terms = new Map<bigint, { maxCapacity: bigint; expiresAt: number | null }>();
  agreementKeys.forEach(([bucketId], i) => {
    const agreement = agreements[i];
    if (!agreement) return;
    const current = terms.get(bucketId) ?? { maxCapacity: 0n, expiresAt: null };
    terms.set(bucketId, {
      maxCapacity:
        agreement.max_bytes > current.maxCapacity ? agreement.max_bytes : current.maxCapacity,
      expiresAt: Math.max(current.expiresAt ?? 0, agreement.expires_at),
    });
  });

  return buckets.map((bucket, i) => {
    if (!bucket) return null;
    const bucketId = bucketIds[i]!;
    const bucketTerms = terms.get(bucketId);
    return {
      bucketId,
      members: members[i]!,
      visibility: bucket.visibility.type as Visibility,
      frozen: bucket.frozen_start_seq !== undefined,
      providerInfo: providersByBucket[i] ?? [],
      maxCapacity: bucketTerms?.maxCapacity ?? 0n,
      expiresAt: bucketTerms?.expiresAt ?? null,
    };
  });
}

/**
 * Every bucket `account` is a member of (any role), from `MemberBuckets`.
 * `readOpts.at` as in {@link getBucketInfos}.
 */
export async function listMemberBuckets(
  api: ParachainApi,
  account: string,
  readOpts: { at: string } = { at: "finalized" },
): Promise<BucketInfo[]> {
  const ids = await api.query.StorageProvider.MemberBuckets.getValue(account, readOpts);
  if (!ids || ids.length === 0) return [];
  const infos = await getBucketInfos(api, ids, readOpts);
  return infos.filter((info): info is BucketInfo => info !== null);
}

/**
 * Restarts of {@link readAtOneBlock} after PAPI unpinned the block of the
 * read. That can happen only between reading the hash and pinning the block.
 */
const MAX_UNPINNED_RETRIES = 2;

/**
 * Run `read` with the hash of the current block of `view`, so every request
 * in it reads the same block. The block stays pinned until `read` ends. When
 * PAPI has already unpinned the block (`BlockNotPinnedError`), `read` starts
 * again at the current block.
 */
export async function readAtOneBlock<T>(
  client: Pick<PolkadotClient, "getFinalizedBlock" | "getBestBlocks" | "hodlBlock">,
  view: "best" | "finalized",
  read: (readOpts: { at: string }) => Promise<T>,
): Promise<T> {
  for (let attempt = 0; ; attempt++) {
    const block =
      view === "finalized" ? await client.getFinalizedBlock() : (await client.getBestBlocks())[0];
    if (!block) throw new Error("the chain client reports no best block");
    let release: (() => void) | undefined;
    try {
      release = client.hodlBlock(block.hash);
      return await read({ at: block.hash });
    } catch (e) {
      if (!(e instanceof BlockNotPinnedError) || attempt >= MAX_UNPINNED_RETRIES) throw e;
    } finally {
      release?.();
    }
  }
}
