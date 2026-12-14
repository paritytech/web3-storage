// SPDX-License-Identifier: Apache-2.0

import { describe, expect, it, vi } from "vitest";

import { getBucketInfos, getMemberBucketIds, listMemberBuckets } from "./buckets.js";

type Member = { account: string; role: { type: string } };

type Bucket = {
  members: Member[];
  visibility: { type: string };
  frozen_start_seq?: bigint;
  primary_providers: string[];
};

function makeApi(opts: {
  buckets: Record<string, Bucket>;
  agreements?: Record<string, { max_bytes: bigint; expires_at: number }>;
  memberBuckets?: bigint[];
}) {
  const multiaddr = new TextEncoder().encode("/ip4/127.0.0.1/tcp/3333");
  const getBuckets = vi.fn(async (keys: [bigint][]) =>
    keys.map(([id]) => opts.buckets[id.toString()]),
  );
  const bucketMembers = vi.fn(
    async (bucketId: bigint, startAfter: string | undefined, limit: number) => {
      const all = opts.buckets[bucketId.toString()]?.members ?? [];
      const from = startAfter === undefined ? 0 : all.findIndex((m) => m.account === startAfter) + 1;
      return all.slice(from, from + limit).map((m) => [m.account, m.role] as const);
    },
  );
  const memberBuckets = vi.fn(
    async (_account: string, startAfter: bigint | undefined, limit: number) => {
      const all = opts.memberBuckets ?? [];
      const from = startAfter === undefined ? 0 : all.indexOf(startAfter) + 1;
      return all.slice(from, from + limit);
    },
  );
  return {
    getBuckets,
    bucketMembers,
    memberBuckets,
    api: {
      apis: { StorageProviderApi: { bucket_members: bucketMembers, member_buckets: memberBuckets } },
      query: {
        StorageProvider: {
          Buckets: { getValues: getBuckets },
          StorageAgreements: {
            getValues: vi.fn(async (keys: [bigint, string][]) =>
              keys.map(([id, provider]) => opts.agreements?.[`${id}:${provider}`]),
            ),
          },
          Providers: {
            getValues: vi.fn(async (keys: [string][]) => keys.map(() => ({ multiaddr }))),
          },
        },
      },
    } as never,
  };
}

const bucket = (overrides: Partial<Bucket> = {}): Bucket => ({
  members: [
    { account: "alice", role: { type: "Admin" } },
    { account: "bob", role: { type: "Writer" } },
    { account: "carol", role: { type: "Reader" } },
  ],
  visibility: { type: "Private" },
  primary_providers: [],
  ...overrides,
});

describe("getBucketInfos", () => {
  it("aligns results with the ids and returns null for a missing bucket", async () => {
    const { api } = makeApi({ buckets: { "1": bucket(), "3": bucket() } });
    const infos = await getBucketInfos(api, [1n, 2n, 3n]);
    expect(infos.map((i) => i?.bucketId ?? null)).toEqual([1n, null, 3n]);
  });

  it("maps roles, visibility and the frozen flag", async () => {
    const { api } = makeApi({
      buckets: { "1": bucket({ visibility: { type: "Public" }, frozen_start_seq: 4n }) },
    });
    const [info] = await getBucketInfos(api, [1n]);
    expect(info!.members.map((m) => m.role)).toEqual(["Admin", "Writer", "Reader"]);
    expect(info!.visibility).toBe("Public");
    expect(info!.frozen).toBe(true);
  });

  it("takes the largest max_bytes and the latest expiry across primaries", async () => {
    const { api } = makeApi({
      buckets: { "1": bucket({ primary_providers: ["p1", "p2"] }) },
      agreements: {
        "1:p1": { max_bytes: 100n, expires_at: 50 },
        "1:p2": { max_bytes: 40n, expires_at: 90 },
      },
    });
    const [info] = await getBucketInfos(api, [1n]);
    expect(info!.maxCapacity).toBe(100n);
    expect(info!.expiresAt).toBe(90);
    expect(info!.providerInfo.map((p) => p.account)).toEqual(["p1", "p2"]);
    expect(info!.providerInfo[0]!.url).toBe("http://127.0.0.1:3333");
  });

  it("returns 0n capacity and null expiry without an agreement", async () => {
    const { api } = makeApi({ buckets: { "1": bucket() } });
    const [info] = await getBucketInfos(api, [1n]);
    expect(info!.frozen).toBe(false);
    expect(info!.maxCapacity).toBe(0n);
    expect(info!.expiresAt).toBeNull();
  });

  it("pages bucket_members until a short page", async () => {
    const members = Array.from({ length: 300 }, (_, i) => ({
      account: `acct${String(i).padStart(3, "0")}`,
      role: { type: i === 0 ? "Admin" : "Reader" },
    }));
    const { api, bucketMembers } = makeApi({ buckets: { "1": bucket({ members }) } });
    const [info] = await getBucketInfos(api, [1n]);
    expect(info!.members.map((m) => m.account)).toEqual(members.map((m) => m.account));
    expect(info!.members[0]!.role).toBe("Admin");
    expect(bucketMembers.mock.calls.map((c) => c[1])).toEqual([undefined, "acct255"]);
  });

  it("does not read members of a missing bucket", async () => {
    const { api, bucketMembers } = makeApi({ buckets: {} });
    await getBucketInfos(api, [1n]);
    expect(bucketMembers).not.toHaveBeenCalled();
  });

  it("reads Buckets once", async () => {
    const { api, getBuckets } = makeApi({
      buckets: { "1": bucket({ primary_providers: ["p1"] }) },
    });
    await getBucketInfos(api, [1n]);
    expect(getBuckets).toHaveBeenCalledTimes(1);
  });
});

describe("listMemberBuckets", () => {
  it("returns an empty list when the account is in no bucket", async () => {
    const { api } = makeApi({ buckets: {}, memberBuckets: undefined });
    expect(await listMemberBuckets(api, "alice")).toEqual([]);
  });

  it("pages member_buckets until an empty page", async () => {
    const ids = Array.from({ length: 300 }, (_, i) => BigInt(i));
    const { api, memberBuckets } = makeApi({ buckets: {}, memberBuckets: ids });
    expect(await getMemberBucketIds(api, "alice")).toEqual(ids);
    expect(memberBuckets.mock.calls.map((c) => c[1])).toEqual([undefined, 255n, 299n]);
  });

  it("returns ids in ascending order whatever order the runtime pages them", async () => {
    const { api } = makeApi({ buckets: {}, memberBuckets: [7n, 2n, 9n, 0n] });
    expect(await getMemberBucketIds(api, "alice")).toEqual([0n, 2n, 7n, 9n]);
  });

  it("skips ids whose bucket no longer exists", async () => {
    const { api } = makeApi({ buckets: { "2": bucket() }, memberBuckets: [1n, 2n] });
    const infos = await listMemberBuckets(api, "alice");
    expect(infos.map((i) => i.bucketId)).toEqual([2n]);
  });
});
