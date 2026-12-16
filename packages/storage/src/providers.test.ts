// SPDX-License-Identifier: Apache-2.0

import { describe, expect, it, vi } from "vitest";

import {
  findMatchingProviders,
  listProviders,
  NO_PRICE_CAP,
  providerIneligibleReasons,
  rankProviders,
  type ProviderRequirements,
  type RankedProvider,
} from "./providers.js";

type Candidate = Omit<RankedProvider, "ineligibleReasons">;

const U64_MAX = (1n << 64n) - 1n;

function provider(overrides: Partial<Candidate> = {}): Candidate {
  return {
    account: "5prov",
    multiaddr: "/ip4/127.0.0.1/tcp/3333",
    stake: 1_000_000n,
    availableCapacity: undefined,
    maxCapacity: 0n,
    committedBytes: 0n,
    pricePerByte: 1n,
    minDuration: 10,
    maxDuration: 1000,
    acceptingPrimary: true,
    minAgreementBytes: 0n,
    replicaSyncPrice: undefined,
    acceptingExtensions: true,
    registeredAt: 1,
    agreementsTotal: 0,
    agreementsExtended: 0,
    agreementsNotExtended: 0,
    agreementsBurned: 0,
    challengesDefended: 0,
    challengesFailed: 0,
    reputation: 100,
    ...overrides,
  };
}

const REQ: ProviderRequirements = {
  bytesNeeded: 1000n,
  minDuration: 100,
  maxPricePerByte: 10n,
  primaryOnly: true,
};

describe("providerIneligibleReasons", () => {
  it("returns no reasons for a provider that meets every requirement", () => {
    expect(providerIneligibleReasons(provider(), REQ, 1n)).toEqual([]);
  });

  it("reports NotAccepting for a primary-only request to a provider that rejects primaries", () => {
    const p = provider({ acceptingPrimary: false, replicaSyncPrice: 5n });
    expect(providerIneligibleReasons(p, REQ, 1n)).toEqual(["NotAccepting"]);
  });

  it("accepts a replica-only provider when the request allows replicas", () => {
    const p = provider({ acceptingPrimary: false, replicaSyncPrice: 5n });
    expect(providerIneligibleReasons(p, { ...REQ, primaryOnly: false }, 1n)).toEqual([]);
  });

  it("reports NotAccepting when the provider takes neither primaries nor replicas", () => {
    const p = provider({ acceptingPrimary: false });
    expect(providerIneligibleReasons(p, { ...REQ, primaryOnly: false }, 1n)).toEqual(["NotAccepting"]);
  });

  it("reports InsufficientCapacity when committed plus needed bytes exceed max capacity", () => {
    const p = provider({ maxCapacity: 1500n, committedBytes: 600n, availableCapacity: 900n });
    expect(providerIneligibleReasons(p, REQ, 1n)).toEqual(["InsufficientCapacity"]);
  });

  it("accepts a request that fills capacity exactly", () => {
    const p = provider({ maxCapacity: 1600n, committedBytes: 600n, availableCapacity: 1000n });
    expect(providerIneligibleReasons(p, REQ, 1n)).toEqual([]);
  });

  it("ignores capacity when max capacity is unlimited", () => {
    const p = provider({ maxCapacity: 0n, committedBytes: 10n ** 15n });
    expect(providerIneligibleReasons(p, REQ, 0n)).toEqual([]);
  });

  it("reports InsufficientStake when stake does not cover committed plus needed bytes", () => {
    const p = provider({ stake: 1599n, committedBytes: 600n });
    expect(providerIneligibleReasons(p, REQ, 1n)).toEqual(["InsufficientStake"]);
    expect(providerIneligibleReasons(provider({ stake: 1600n, committedBytes: 600n }), REQ, 1n)).toEqual([]);
  });

  it("reports InsufficientCapacity and InsufficientStake when committed plus needed bytes overflow u64", () => {
    const p = provider({ maxCapacity: U64_MAX, committedBytes: U64_MAX, stake: NO_PRICE_CAP });
    expect(providerIneligibleReasons(p, REQ, 0n)).toEqual(["InsufficientCapacity", "InsufficientStake"]);
  });

  it("reports InsufficientStake when the required stake overflows u128", () => {
    const p = provider({ stake: NO_PRICE_CAP, committedBytes: 0n });
    expect(providerIneligibleReasons(p, REQ, NO_PRICE_CAP)).toEqual(["InsufficientStake"]);
  });

  it("reports BelowMinAgreementBytes when the request is smaller than the provider minimum", () => {
    const p = provider({ minAgreementBytes: 1001n });
    expect(providerIneligibleReasons(p, REQ, 1n)).toEqual(["BelowMinAgreementBytes"]);
  });

  it("reports PriceTooHigh when the provider price exceeds the cap", () => {
    const p = provider({ pricePerByte: 11n });
    expect(providerIneligibleReasons(p, REQ, 1n)).toEqual(["PriceTooHigh"]);
  });

  it("reports DurationMismatch when the duration is outside the provider range", () => {
    expect(providerIneligibleReasons(provider({ minDuration: 101 }), REQ, 1n)).toEqual(["DurationMismatch"]);
    expect(providerIneligibleReasons(provider({ maxDuration: 99 }), REQ, 1n)).toEqual(["DurationMismatch"]);
  });

  it("reports every failing requirement", () => {
    const p = provider({
      acceptingPrimary: false,
      maxCapacity: 500n,
      stake: 0n,
      minAgreementBytes: 2000n,
      pricePerByte: 11n,
      minDuration: 200,
    });
    expect(providerIneligibleReasons(p, REQ, 1n)).toEqual([
      "NotAccepting",
      "InsufficientCapacity",
      "InsufficientStake",
      "BelowMinAgreementBytes",
      "PriceTooHigh",
      "DurationMismatch",
    ]);
  });
});

describe("rankProviders", () => {
  it("orders eligible first, then by price ascending, then by free capacity descending", () => {
    const ranked = rankProviders(
      [
        provider({ account: "ineligible-cheap", pricePerByte: 0n, minDuration: 500 }),
        provider({ account: "expensive", pricePerByte: 5n }),
        provider({ account: "cheap-small", pricePerByte: 2n, maxCapacity: 2000n, availableCapacity: 2000n }),
        provider({ account: "cheap-unlimited", pricePerByte: 2n }),
        provider({ account: "cheap-large", pricePerByte: 2n, maxCapacity: 9000n, availableCapacity: 9000n }),
      ],
      REQ,
      1n,
    );
    expect(ranked.map((p) => p.account)).toEqual([
      "cheap-unlimited",
      "cheap-large",
      "cheap-small",
      "expensive",
      "ineligible-cheap",
    ]);
    expect(ranked[0].ineligibleReasons).toEqual([]);
    expect(ranked[4].ineligibleReasons).toEqual(["DurationMismatch"]);
  });

  it("orders ineligible providers by price among themselves", () => {
    const ranked = rankProviders(
      [
        provider({ account: "b", pricePerByte: 4n, acceptingPrimary: false }),
        provider({ account: "a", pricePerByte: 3n, acceptingPrimary: false }),
      ],
      REQ,
      1n,
    );
    expect(ranked.map((p) => p.account)).toEqual(["a", "b"]);
  });
});

function chainInfo(overrides: Record<string, unknown> = {}) {
  return {
    multiaddr: new TextEncoder().encode("/ip4/127.0.0.1/tcp/3333"),
    public_key: new Uint8Array(32),
    stake: 1_000_000n,
    committed_bytes: 0n,
    min_duration: 10,
    max_duration: 1000,
    price_per_byte: 1n,
    accepting_primary: true,
    replica_sync_price: undefined,
    accepting_extensions: true,
    max_capacity: 0n,
    min_agreement_bytes: 0n,
    available_capacity: undefined,
    stats: {
      registered_at: 7,
      agreements_total: 3,
      agreements_extended: 1,
      agreements_not_extended: 1,
      agreements_burned: 0,
      challenges_received_authorized: 2,
      challenges_received_public: 1,
      challenges_failed: 1,
      reputation: 80,
    },
    ...overrides,
  };
}

function chainApi(entries: Array<[string, ReturnType<typeof chainInfo>]>, minStakePerByte: bigint) {
  const providers = vi.fn(async () => entries);
  const minStake = vi.fn(async () => minStakePerByte);
  const api = {
    apis: { StorageProviderApi: { providers } },
    constants: { StorageProvider: { MinStakePerByte: minStake } },
  } as never;
  return { api, providers, minStake };
}

describe("findMatchingProviders", () => {
  it("ranks every provider from the providers runtime API against the MinStakePerByte constant", async () => {
    const { api, providers, minStake } = chainApi(
      [
        ["5poor", chainInfo({ stake: 10n })],
        ["5rich", chainInfo({ price_per_byte: 3n })],
      ],
      1n,
    );
    const ranked = await findMatchingProviders(api, REQ, 10);

    expect(providers).toHaveBeenCalledWith(undefined, 256, { at: "finalized" });
    expect(minStake).toHaveBeenCalled();
    expect(ranked.map((p) => [p.account, p.ineligibleReasons])).toEqual([
      ["5rich", []],
      ["5poor", ["InsufficientStake"]],
    ]);
    expect(ranked[0]).not.toHaveProperty("matchScore");
    expect(ranked[0]).not.toHaveProperty("partialReason");
    expect(ranked[0]).toMatchObject({
      multiaddr: "/ip4/127.0.0.1/tcp/3333",
      pricePerByte: 3n,
      availableCapacity: undefined,
      registeredAt: 7,
      agreementsTotal: 3,
      challengesDefended: 3,
      challengesFailed: 1,
      reputation: 80,
    });
  });

  it("returns at most limit providers and reads at the given block", async () => {
    const { api, providers } = chainApi(
      [
        ["5a", chainInfo()],
        ["5b", chainInfo()],
        ["5c", chainInfo()],
      ],
      0n,
    );
    const ranked = await findMatchingProviders(api, REQ, 2, { at: "best" });
    expect(ranked).toHaveLength(2);
    expect(providers).toHaveBeenCalledWith(undefined, 256, { at: "best" });
  });
});

describe("reading every provider by cursor", () => {
  // Runtime behavior: key order, start after the cursor, at most 256 per page.
  function pagedChain(accounts: string[]) {
    const providers = vi.fn(async (startAfter: string | undefined, limit: number) => {
      const from = startAfter === undefined ? 0 : accounts.indexOf(startAfter) + 1;
      return accounts.slice(from, from + Math.min(limit, 256)).map((a) => [a, chainInfo()] as const);
    });
    const api = { apis: { StorageProviderApi: { providers } } } as never;
    return { api, providers };
  }

  it("returns each of 600 providers once, 256 per call, never asking for u32::MAX", async () => {
    const accounts = Array.from({ length: 600 }, (_, i) => `5acct${String(i).padStart(3, "0")}`);
    const { api, providers } = pagedChain(accounts);

    const listed = await listProviders(api);

    expect(listed.map((p) => p.account).sort()).toEqual(accounts);
    expect(providers.mock.calls).toEqual([
      [undefined, 256],
      [accounts[255], 256],
      [accounts[511], 256],
    ]);
  });

  it("asks once more after a final page that is exactly full", async () => {
    const accounts = Array.from({ length: 256 }, (_, i) => `5acct${String(i).padStart(3, "0")}`);
    const { api, providers } = pagedChain(accounts);

    expect(await listProviders(api)).toHaveLength(256);
    expect(providers).toHaveBeenCalledTimes(2);
  });
});
