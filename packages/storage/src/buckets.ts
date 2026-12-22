// SPDX-License-Identifier: Apache-2.0

/**
 * Layer 0 bucket reads. The chain stores no name and no type for a bucket,
 * so a drive and an S3 bucket are both identified by the bucket id only.
 */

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
 * Members of `bucketId` and their roles, paged through `bucket_members`.
 *
 * Paging ends at an empty page. With `memberCount` (the bucket's
 * `member_count`), it also ends when that many members are read, which saves
 * the request for the empty page. After reading more members than
 * `memberCount`, only an empty page ends it. A `memberCount` below the number
 * of stored members is detected only when a page passes it; when a page ends
 * exactly at `memberCount`, the paging stops there. Throws if a page ends at
 * the cursor it started after.
 */
export async function getBucketMembers(
  api: ParachainApi,
  bucketId: bigint,
  readOpts: { at: string; signal?: AbortSignal } = { at: "finalized" },
  memberCount?: number,
): Promise<BucketMember[]> {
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

/**
 * Read the given buckets in one batched query per storage map, plus the paged `bucket_members` runtime API per bucket. Returns an
 * array aligned with `bucketIds`; an entry is null when the bucket does not
 * exist.
 */
export async function getBucketInfos(
  api: ParachainApi,
  bucketIds: bigint[],
  readOpts: { at: "best" | "finalized" } = { at: "finalized" },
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
  const [agreements, providersByBucket] = await Promise.all([
    api.query.StorageProvider.StorageAgreements.getValues(agreementKeys, readOpts),
    resolveBucketProviders(api, buckets, readOpts),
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

  const members = await Promise.all(
    buckets.map((bucket, i) =>
      bucket
        ? getBucketMembers(api, bucketIds[i]!, readOpts, bucket.member_count)
        : Promise.resolve([]),
    ),
  );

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

/** Every bucket `account` is a member of (any role), from `MemberBuckets`. */
export async function listMemberBuckets(
  api: ParachainApi,
  account: string,
  readOpts: { at: "best" | "finalized" } = { at: "finalized" },
): Promise<BucketInfo[]> {
  const ids = await api.query.StorageProvider.MemberBuckets.getValue(account, readOpts);
  if (!ids || ids.length === 0) return [];
  const infos = await getBucketInfos(api, ids, readOpts);
  return infos.filter((info): info is BucketInfo => info !== null);
}
