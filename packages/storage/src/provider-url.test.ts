// SPDX-License-Identifier: Apache-2.0

import { describe, expect, it, vi } from "vitest";

import { toSs58 } from "./address.js";

import { discoverAcceptingProvider, resolveCreationTerms } from "./provider-url.js";

const SIGNED = {
  terms: {
    owner: "5owner",
    max_bytes: "1024",
    duration: 100,
    price_per_byte: "1",
    valid_until: 200,
    nonce: "0",
  },
  signature: "0x01" + "ab".repeat(64),
};

const utf8 = (s: string) => new TextEncoder().encode(s);

type ProviderEntry = [string, Record<string, unknown>];

/** An SS58 account id filled with `seed`. */
const account = (seed: number) => toSs58(new Uint8Array(32).fill(seed));

/** Provider settings and the change that makes each listed requirement fail. */
const FAILING: Record<string, Record<string, unknown>> = {
  NotAccepting: { accepting_primary: false },
  BelowMinAgreementBytes: { min_agreement_bytes: 1n << 40n },
  DurationMismatch: { max_duration: 1 },
};

/** A `providers` runtime API entry; pass a reason to make it ineligible. */
function entry(seed: number, port: number, reason?: string): ProviderEntry {
  return [
    account(seed),
    {
      multiaddr: utf8(`/ip4/127.0.0.1/tcp/${port}`),
      stake: 1n << 64n,
      committed_bytes: 0n,
      min_duration: 1,
      max_duration: 1000,
      price_per_byte: 1n,
      accepting_primary: true,
      replica_sync_price: undefined,
      accepting_extensions: true,
      max_capacity: 0n,
      min_agreement_bytes: 0n,
      available_capacity: undefined,
      stats: {
        registered_at: 0,
        agreements_total: 0,
        agreements_extended: 0,
        agreements_not_extended: 0,
        agreements_burned: 0,
        challenges_received_authorized: 0,
        challenges_received_public: 0,
        challenges_failed: 0,
        reputation: 0,
      },
      ...(reason === undefined ? {} : FAILING[reason]),
    },
  ];
}

function fakeApi(opts: { providers?: ProviderEntry[]; byAddress?: Record<string, unknown> } = {}) {
  return {
    apis: {
      StorageProviderApi: {
        providers: vi.fn(async () => opts.providers ?? []),
      },
    },
    constants: {
      StorageProvider: {
        MinStakePerByte: vi.fn(async () => 1n),
      },
    },
    query: {
      StorageProvider: {
        Providers: {
          getValue: vi.fn(async (addr: string) => opts.byAddress?.[addr]),
        },
        AgreementNonces: {
          getValue: vi.fn(async () => 0n),
        },
      },
    },
  } as never;
}

function jsonFetch() {
  const calls: Array<{ url: string; init?: RequestInit }> = [];
  const fetchImpl = vi.fn(async (url: RequestInfo | URL, init?: RequestInit) => {
    calls.push({ url: String(url), init });
    return new Response(JSON.stringify(SIGNED), { status: 200 });
  });
  return { calls, fetchImpl };
}

describe("resolveCreationTerms", () => {
  it("negotiates against an explicit provider URL and returns provider + signed terms", async () => {
    const { calls, fetchImpl } = jsonFetch();
    const res = await resolveCreationTerms(fakeApi(), {
      owner: "5own",
      maxBytes: 1024n,
      duration: 100,
      provider: { address: "5prov", url: "http://prov.test" },
      fetchOpts: { fetchImpl: fetchImpl as never },
    });
    expect(calls[0].url).toBe("http://prov.test/negotiate");
    // bigint terms are serialized as decimal strings on the wire.
    expect(JSON.parse(String(calls[0].init!.body))).toMatchObject({
      owner: "5own",
      max_bytes: "1024",
      duration: 100,
      nonce: "0",
    });
    expect(res.provider.address).toBe("5prov");
    expect(res.signedTerms).toEqual(SIGNED);
  });

  it("reads an address-only provider's entry once for both its URL and price", async () => {
    const { calls, fetchImpl } = jsonFetch();
    const api = fakeApi({
      byAddress: {
        "5prov": {
          settings: { accepting_primary: true, price_per_byte: 7n },
          multiaddr: utf8("/ip4/127.0.0.1/tcp/3333"),
        },
      },
    });
    await resolveCreationTerms(api, {
      owner: "5own",
      maxBytes: 1024n,
      duration: 100,
      provider: { address: "5prov" },
      fetchOpts: { fetchImpl: fetchImpl as never },
    });
    expect(calls[0].url).toBe("http://127.0.0.1:3333/negotiate");
    expect(JSON.parse(String(calls[0].init!.body))).toMatchObject({ price_per_byte: "7" });
    expect(
      (api as { query: { StorageProvider: { Providers: { getValue: { mock: { calls: unknown[] } } } } } })
        .query.StorageProvider.Providers.getValue.mock.calls,
    ).toHaveLength(1);
  });

  it("discovers a provider that fits the requested size and duration", async () => {
    const { calls, fetchImpl } = jsonFetch();
    const api = fakeApi({ providers: [entry(1, 1, "BelowMinAgreementBytes"), entry(2, 2)] });
    const res = await resolveCreationTerms(api, {
      owner: "5own",
      maxBytes: 1024n,
      duration: 100,
      fetchOpts: { fetchImpl: fetchImpl as never },
    });
    expect(res.provider.address).toBe(account((2)));
    expect(calls[0].url).toBe("http://127.0.0.1:2/negotiate");
  });

  it("uses pre-negotiated signedTerms without an HTTP round-trip", async () => {
    const { calls, fetchImpl } = jsonFetch();
    const res = await resolveCreationTerms(fakeApi(), {
      owner: "5own",
      maxBytes: 1n,
      duration: 1,
      provider: { address: "5prov" },
      signedTerms: SIGNED as never,
      fetchOpts: { fetchImpl: fetchImpl as never },
    });
    expect(calls).toHaveLength(0);
    expect(res).toEqual({ provider: { address: "5prov" }, signedTerms: SIGNED });
  });

  it("rejects signedTerms without a provider address", async () => {
    await expect(
      resolveCreationTerms(fakeApi(), {
        owner: "5own",
        maxBytes: 1n,
        duration: 1,
        signedTerms: SIGNED as never,
      }),
    ).rejects.toThrow(/provider\.address/);
  });
});

describe("discoverAcceptingProvider", () => {
  const want = { maxBytes: 1024n, duration: 100 };

  it("reads every provider at the given block", async () => {
    const api = fakeApi({ providers: [entry(1, 3333)] });
    await discoverAcceptingProvider(api, { ...want, readOpts: { at: "best" } });
    const call = (api as { apis: { StorageProviderApi: { providers: { mock: { calls: unknown[][] } } } } })
      .apis.StorageProviderApi.providers.mock.calls[0];
    expect(call).toEqual([0, 0xffff_ffff, { at: "best" }]);
  });

  it("skips ineligible providers and applies the URL override", async () => {
    const providers = [entry(1, 1, "NotAccepting"), entry(2, 3333)];
    const choice = await discoverAcceptingProvider(fakeApi({ providers }), {
      ...want,
      urlOverride: "http://dev.test",
    });
    expect(choice).toEqual({ address: account(2), url: "http://dev.test" });
  });

  it("resolves the URL from the registered multiaddr when no override is given", async () => {
    const choice = await discoverAcceptingProvider(fakeApi({ providers: [entry(1, 3333)] }), want);
    expect(choice).toEqual({ address: account(1), url: "http://127.0.0.1:3333" });
  });

  it("skips an eligible provider without a resolvable HTTP endpoint", async () => {
    const [address, info] = entry(1, 1);
    const noHttp: ProviderEntry = [address, { ...info, multiaddr: utf8("/dns4/example/udp/1") }];
    const choice = await discoverAcceptingProvider(fakeApi({ providers: [noHttp, entry(2, 2)] }), want);
    expect(choice.address).toBe(account(2));
  });

  it("throws naming the requested size and duration when none qualifies", async () => {
    await expect(
      discoverAcceptingProvider(fakeApi({ providers: [entry(1, 1, "DurationMismatch")] }), want),
    ).rejects.toThrow(/1024 bytes for 100 blocks/);
  });
});
