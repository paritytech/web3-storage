// SPDX-License-Identifier: Apache-2.0

import { BlockNotPinnedError } from "polkadot-api";
import { describe, expect, it, vi } from "vitest";

import {
  getBucketInfos,
  getMemberBucketIds,
  listMemberBuckets,
  readAtOneBlock,
} from "./buckets.js";

/** Read options with a block hash: every value is from one block. */
const AT_BLOCK = { at: "0xb10c" };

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
  /** The fake `bucket_members` ignores `startAfter` and returns the first page again. */
  ignoreCursor?: boolean;
}) {
  const multiaddr = new TextEncoder().encode("/ip4/127.0.0.1/tcp/3333");
  const getBuckets = vi.fn(async (keys: [bigint][]) =>
    keys.map(([id]) => {
      const found = opts.buckets[id.toString()];
      return found;
    }),
  );
  const bucketMembers = vi.fn(
    async (
      bucketId: bigint,
      startAfter: string | undefined,
      limit: number,
      _readOpts?: unknown,
    ) => {
      const all = opts.buckets[bucketId.toString()]?.members ?? [];
      const from =
        startAfter === undefined || opts.ignoreCursor
          ? 0
          : all.findIndex((m) => m.account === startAfter) + 1;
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

const readers = (count: number): Member[] =>
  Array.from({ length: count }, (_, i) => ({ account: `acct${i}`, role: { type: "Reader" } }));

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

  it("pages bucket_members until a page below the requested size", async () => {
    const members = readers(300);
    const { api, bucketMembers } = makeApi({ buckets: { "1": bucket({ members }) } });
    const [info] = await getBucketInfos(api, [1n], AT_BLOCK);
    expect(info!.members.map((m) => m.account)).toEqual(members.map((m) => m.account));
    expect(bucketMembers.mock.calls.map((c) => c[1])).toEqual([undefined, "acct255"]);
    expect(bucketMembers.mock.calls.map((c) => c[3])).toEqual([AT_BLOCK, AT_BLOCK]);
  });

  it("reads the members of a small bucket in one request", async () => {
    const { api, bucketMembers } = makeApi({ buckets: { "1": bucket() } });
    const [info] = await getBucketInfos(api, [1n]);
    expect(info!.members.map((m) => m.account)).toEqual(["alice", "bob", "carol"]);
    expect(bucketMembers).toHaveBeenCalledTimes(1);
  });

  it("reads an empty page after a full last page", async () => {
    const members = readers(256);
    const { api, bucketMembers } = makeApi({ buckets: { "1": bucket({ members }) } });
    const [info] = await getBucketInfos(api, [1n]);
    expect(info!.members).toHaveLength(256);
    expect(bucketMembers.mock.calls.map((c) => c[1])).toEqual([undefined, "acct255"]);
  });

  it("throws when bucket_members returns the same page again", async () => {
    const { api } = makeApi({
      buckets: { "1": bucket({ members: readers(300) }) },
      ignoreCursor: true,
    });
    await expect(getBucketInfos(api, [1n])).rejects.toThrow(
      "bucket_members repeated the page after acct255 for bucket 1",
    );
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

describe("readAtOneBlock", () => {
  const release = vi.fn();
  const client = (finalized: string[], best: string[] = []) => ({
    getFinalizedBlock: vi.fn(async () => ({ hash: finalized.shift()! }) as never),
    getBestBlocks: vi.fn(async () => best.map((hash) => ({ hash })) as never),
    hodlBlock: vi.fn((_hash: string) => release),
  });
  const unpinned = () => new BlockNotPinnedError("0x01", "test");

  it("passes the finalized block hash to the read", async () => {
    const read = vi.fn(async (readOpts: { at: string }) => readOpts.at);
    expect(await readAtOneBlock(client(["0x01"]), "finalized", read)).toBe("0x01");
    expect(read).toHaveBeenCalledTimes(1);
  });

  it("pins the block during the read and releases it after", async () => {
    release.mockClear();
    const blocks = client(["0x01"]);
    await readAtOneBlock(blocks, "finalized", async () => {
      expect(blocks.hodlBlock).toHaveBeenCalledWith("0x01");
      expect(release).not.toHaveBeenCalled();
    });
    expect(release).toHaveBeenCalledTimes(1);
  });

  it("starts again when the block is unpinned before it is pinned", async () => {
    const blocks = client(["0x01", "0x02"]);
    blocks.hodlBlock.mockImplementationOnce(() => {
      throw unpinned();
    });
    const read = vi.fn(async (readOpts: { at: string }) => readOpts.at);
    expect(await readAtOneBlock(blocks, "finalized", read)).toBe("0x02");
    expect(read).toHaveBeenCalledTimes(1);
  });

  it("passes the first best block hash to the read", async () => {
    const read = async (readOpts: { at: string }) => readOpts.at;
    expect(await readAtOneBlock(client([], ["0x0b", "0x0a"]), "best", read)).toBe("0x0b");
  });

  it("fails when the client reports no best block", async () => {
    await expect(readAtOneBlock(client([]), "best", async () => 0)).rejects.toThrow(
      "the chain client reports no best block",
    );
  });

  it("starts again at the current block after BlockNotPinnedError", async () => {
    const signals: AbortSignal[] = [];
    const read = vi.fn(async (readOpts: { at: string; signal: AbortSignal }) => {
      signals.push(readOpts.signal);
      if (readOpts.at === "0x01") throw unpinned();
      return readOpts.at;
    });
    expect(await readAtOneBlock(client(["0x01", "0x02"]), "finalized", read)).toBe("0x02");
    // The requests of the first attempt are aborted.
    expect(signals[0]!.aborted).toBe(true);
  });

  it("stops after two restarts", async () => {
    const read = vi.fn(async () => {
      throw unpinned();
    });
    const blocks = client(["0x01", "0x02", "0x03", "0x04"]);
    await expect(readAtOneBlock(blocks, "finalized", read)).rejects.toBeInstanceOf(
      BlockNotPinnedError,
    );
    expect(read).toHaveBeenCalledTimes(3);
  });

  it("does not restart on another error", async () => {
    const read = vi.fn(async () => {
      throw new Error("chain down");
    });
    await expect(readAtOneBlock(client(["0x01", "0x02"]), "finalized", read)).rejects.toThrow(
      "chain down",
    );
    expect(read).toHaveBeenCalledTimes(1);
  });
});
