// SPDX-License-Identifier: Apache-2.0

/**
 * Provider endpoint resolution: on-chain
 * multiaddr lookup with a per-bucket cache, plus the watchValue-based wait
 * for a provider to accept a freshly created bucket's agreement.
 */

import {
  negotiateTerms,
  type HttpFetchOpts,
  type NegotiateRequest,
  type SignedTerms,
} from "@web3-storage/core";
import { parseMultiaddrToUrl, resolveProviderEndpoint, toSs58, type ParachainApi } from "./address.js";
import { getAgreementNonce } from "./pallets/storage-provider.js";
import { ALL_PROVIDERS, NO_PRICE_CAP } from "./providers.js";
import { waitForPrimaryProvider, type WaitOpts } from "./waits.js";

export type NegotiateProviderResult =
  | { ok: true; url: string; signed: SignedTerms }
  | { ok: false; error: string };

/**
 * A primary provider of a bucket.
 */
export interface PrimaryProviderInfo {
  account: string;
  multiaddr: string;
  /** Resolved HTTP(S) base URL, or `null` if the multiaddr isn't an HTTP endpoint. */
  url: string | null;
}

/**
 * Resolve the primary-provider info for each given bucket record,
 * reading every provider in one batched query. Returns an array aligned
 * with `buckets`; each entry is that bucket's primary providers (possibly
 * empty).
 */
export async function resolveBucketProviders(
  api: ParachainApi,
  buckets: ({ primary_providers: string[] } | undefined)[],
  readOpts: { at: "best" | "finalized" } = { at: "finalized" },
): Promise<PrimaryProviderInfo[][]> {
  if (buckets.length === 0) return [];
  const providerMap = await resolveProviderRecords(
    api,
    buckets.flatMap((info) => info?.primary_providers ?? []),
    readOpts,
  );
  return buckets.map((info) =>
    (info?.primary_providers ?? [])
      .map((account) => providerMap.get(account))
      .filter((p): p is PrimaryProviderInfo => p != null),
  );
}

/**
 * The registered multiaddr and its HTTP(S) URL of each given account, read in
 * one batched query. An account without a registration has no entry.
 */
async function resolveProviderRecords(
  api: ParachainApi,
  accounts: string[],
  readOpts: { at: "best" | "finalized" },
): Promise<Map<string, PrimaryProviderInfo>> {
  const unique = [...new Set(accounts)];
  const records = await api.query.StorageProvider.Providers.getValues(
    unique.map((account) => [account] as const),
    readOpts,
  );
  const decoder = new TextDecoder();
  const providers = new Map<string, PrimaryProviderInfo>();
  unique.forEach((account, i) => {
    const record = records[i];
    if (!record) return;
    const multiaddr = decoder.decode(record.multiaddr);
    providers.set(account, { account, multiaddr, url: parseMultiaddrToUrl(multiaddr) });
  });
  return providers;
}

/** A provider of a bucket and what the chain records about its copy. */
export interface ReadProvider {
  /** HTTP(S) base URL of the provider node. */
  url: string;
  /** Primary agreement (`true`) or replica agreement (`false`). */
  primary: boolean;
  /**
   * The provider signed the bucket's current snapshot (primary) or confirmed
   * a sync to it (replica).
   */
  acknowledgedSnapshot: boolean;
}

/**
 * Provider URLs in the order a read queries them:
 *
 * 1. primaries that signed the current snapshot;
 * 2. replicas that confirmed a sync to the current snapshot;
 * 3. the other primaries, which can contain data appended after the last
 *    checkpoint;
 * 4. the other replicas.
 *
 * Providers of one group keep their order. A URL appears once.
 */
export function readOrder(providers: readonly ReadProvider[]): string[] {
  const group = (p: ReadProvider) => (p.acknowledgedSnapshot ? 0 : 2) + (p.primary ? 0 : 1);
  const sorted = providers
    .map((provider, index) => ({ provider, index }))
    .sort((a, b) => group(a.provider) - group(b.provider) || a.index - b.index);
  return [...new Set(sorted.map(({ provider }) => provider.url))];
}

/**
 * Read the bucket's providers from chain and return their URLs in read order
 * (see {@link readOrder}). The list omits a provider without a registration
 * or with a multiaddr that is not an HTTP(S) endpoint. Throws when the bucket
 * does not exist.
 */
export async function resolveReadProviderUrls(
  api: ParachainApi,
  bucketId: bigint,
  readOpts: { at: "best" | "finalized" } = { at: "finalized" },
): Promise<string[]> {
  const [bucket, agreements] = await Promise.all([
    api.query.StorageProvider.Buckets.getValue(bucketId, readOpts),
    api.query.StorageProvider.StorageAgreements.getEntries(bucketId, readOpts),
  ]);
  if (!bucket) throw new Error(`Bucket ${bucketId} not found on chain`);

  const snapshot = bucket.snapshot;
  const signers = snapshot ? Array.from(snapshot.primary_signers) : [];
  const accounts: { account: string; primary: boolean; acknowledgedSnapshot: boolean }[] =
    bucket.primary_providers.map((account, i) => ({
      account,
      primary: true,
      acknowledgedSnapshot: Boolean(signers[i]),
    }));
  for (const { keyArgs, value } of agreements) {
    if (value.role.type !== "Replica") continue;
    const synced = value.role.value.last_sync?.commitment;
    accounts.push({
      account: keyArgs[1],
      primary: false,
      acknowledgedSnapshot:
        synced !== undefined &&
        snapshot !== undefined &&
        synced.mmr_root.toLowerCase() === snapshot.commitment.mmr_root.toLowerCase() &&
        synced.start_seq === snapshot.commitment.start_seq &&
        synced.leaf_count === snapshot.commitment.leaf_count,
    });
  }

  const records = await resolveProviderRecords(
    api,
    accounts.map(({ account }) => account),
    readOpts,
  );
  const providers: ReadProvider[] = [];
  for (const { account, primary, acknowledgedSnapshot } of accounts) {
    const url = records.get(account)?.url;
    if (url) providers.push({ url, primary, acknowledgedSnapshot });
  }
  return readOrder(providers);
}

/**
 * Resolve a provider's multiaddr to a base URL and negotiate signed terms in
 * one step — the shared core of the create-bucket / create-drive flows. Returns
 * a discriminated result instead of throwing so UI callers can surface the
 * message inline (a null multiaddr and a failed /negotiate both yield
 * `{ ok: false, error }`).
 */
export async function negotiateProviderTerms(
  provider: { account: string; multiaddr: string },
  request: NegotiateRequest,
): Promise<NegotiateProviderResult> {
  const url = parseMultiaddrToUrl(provider.multiaddr);
  if (!url) {
    return {
      ok: false,
      error: `Provider ${provider.account} has an unparseable multiaddr: ${provider.multiaddr}`,
    };
  }
  try {
    const signed = await negotiateTerms(url, request);
    return { ok: true, url, signed };
  } catch (err) {
    return {
      ok: false,
      error: err instanceof Error ? err.message : "Failed to negotiate with provider",
    };
  }
}

export class ProviderUrlResolver {
  private cache = new Map<string, string>();
  private readCache = new Map<string, Promise<string[]>>();

  constructor(
    private readonly api: ParachainApi,
    /** Explicit override (dev/tests) — skips on-chain resolution entirely. */
    private readonly override?: string,
    /** Read view for plain lookups. Finalized = UI-grade default. */
    private readonly readOpts: { at: "best" | "finalized" } = { at: "finalized" },
  ) {}

  async get(bucketId: bigint): Promise<string> {
    if (this.override) return this.override;
    const key = bucketId.toString();
    const cached = this.cache.get(key);
    if (cached) return cached;
    const url = await resolveProviderEndpoint(this.api, bucketId, this.readOpts);
    this.cache.set(key, url);
    return url;
  }

  /**
   * The provider URLs a read of `bucketId` queries, in order (see
   * {@link readOrder}). The resolver returns the same array for a bucket
   * until {@link invalidate}; `readBlobFromProviders` moves the provider that
   * served a blob to its front. The order does not follow later checkpoints.
   * Concurrent calls for one bucket share one chain resolution.
   */
  getReadUrls(bucketId: bigint): Promise<string[]> {
    if (this.override) return Promise.resolve([this.override]);
    const key = bucketId.toString();
    const cached = this.readCache.get(key);
    if (cached) return cached;
    const urls = resolveReadProviderUrls(this.api, bucketId, this.readOpts).then((urls) => {
      if (urls.length === 0) {
        throw new Error(`Bucket ${bucketId} has no provider with an HTTP endpoint`);
      }
      return urls;
    });
    this.readCache.set(key, urls);
    // A failed resolution is not kept: the next call resolves again.
    urls.catch(() => {
      if (this.readCache.get(key) === urls) this.readCache.delete(key);
    });
    return urls;
  }

  invalidate(bucketId?: bigint): void {
    if (bucketId !== undefined) {
      this.cache.delete(bucketId.toString());
      this.readCache.delete(bucketId.toString());
    } else {
      this.cache.clear();
      this.readCache.clear();
    }
  }

  /**
   * Wait until `bucketId` has a primary provider, then resolve and cache its
   * HTTP endpoint. `opts.onTick` drives caller-side progress text.
   */
  async waitForProvider(bucketId: bigint, opts: WaitOpts = {}): Promise<string> {
    if (this.override) return this.override;
    this.invalidate(bucketId);
    await waitForPrimaryProvider(this.api, bucketId, { timeoutMs: 150_000, ...opts });
    // The acceptance was just observed at the best head — resolve there too,
    // or a finalized read could lag the very event that unblocked us.
    const url = await resolveProviderEndpoint(this.api, bucketId, { at: "best" });
    this.cache.set(bucketId.toString(), url);
    return url;
  }
}

/** A provider to negotiate with: chain account + its HTTP(S) base URL. */
export interface ProviderChoice {
  address: string;
  /** /negotiate base URL. Omitted means "resolve from the registered multiaddr". */
  url?: string;
}

/**
 * Pick an on-chain provider that would accept a primary agreement for
 * `maxBytes` over `duration` and exposes a resolvable HTTP endpoint. The
 * `find_matching_providers` runtime API decides eligibility: a provider
 * qualifies when it reports no partial-match reason. `urlOverride` (a dev/test
 * provider URL) wins over the registered multiaddr — the local dev provider
 * registers as the accepting provider, and all UIs/examples point at one URL.
 * Throws when none qualifies.
 */
export async function discoverAcceptingProvider(
  api: ParachainApi,
  {
    maxBytes,
    duration,
    readOpts = { at: "finalized" },
    urlOverride,
  }: {
    maxBytes: bigint;
    duration: number;
    readOpts?: { at: "best" | "finalized" };
    urlOverride?: string;
  },
): Promise<{ address: string; url: string }> {
  const matches = await api.apis.StorageProviderApi.find_matching_providers(
    {
      bytes_needed: maxBytes,
      min_duration: duration,
      max_price_per_byte: NO_PRICE_CAP,
      primary_only: true,
    },
    ALL_PROVIDERS,
    readOpts,
  );
  for (const match of matches) {
    if (match.partial_reason !== undefined) continue;
    const url =
      urlOverride ?? parseMultiaddrToUrl(new TextDecoder().decode(match.info.multiaddr));
    if (url) return { address: toSs58(match.account), url };
  }
  throw new Error(
    `no provider accepts a primary agreement of ${maxBytes} bytes for ${duration} blocks (register one, or pass an explicit provider)`,
  );
}

export interface ResolveCreationTermsOpts {
  owner: string;
  maxBytes: bigint;
  duration: number;
  /** Explicit provider; auto-discovered when omitted. */
  provider?: ProviderChoice;
  /** Pre-negotiated terms (skips /negotiate); requires `provider.address`. */
  signedTerms?: SignedTerms;
  /** Dev/test provider URL — used for discovery and address-only providers. */
  urlOverride?: string;
  /**
   * Price the request quotes. The provider's /negotiate requires this field
   * and validates it against its listed price; defaults to the chosen
   * provider's on-chain `price_per_byte`.
   */
  pricePerByte?: bigint;
  readOpts?: { at: "best" | "finalized" };
  fetchOpts?: HttpFetchOpts;
}

/**
 * The negotiate half of the negotiate -> establish flow for bucket
 * creation: pick a provider (explicit or discovered), POST /negotiate, and
 * return the provider account + provider-signed terms ready for
 * `create_bucket_with_primary`. Pass `signedTerms` to skip the
 * HTTP round-trip entirely (the caller pre-negotiated).
 */
export async function resolveCreationTerms(
  api: ParachainApi,
  opts: ResolveCreationTermsOpts,
): Promise<{ provider: { address: string }; signedTerms: SignedTerms }> {
  if (opts.signedTerms) {
    const address = opts.provider?.address;
    if (!address) {
      throw new Error("signedTerms requires provider.address (who signed the terms)");
    }
    return { provider: { address }, signedTerms: opts.signedTerms };
  }

  let choice: { address: string; url: string };
  // The provider's listed price, when the provider entry was already read.
  let listedPrice: bigint | undefined;
  if (opts.provider?.address) {
    const url = opts.provider.url ?? opts.urlOverride;
    if (url) {
      choice = { address: opts.provider.address, url };
    } else {
      // Address only: resolve its /negotiate URL from the registered multiaddr.
      const info = await api.query.StorageProvider.Providers.getValue(
        opts.provider.address,
        opts.readOpts ?? { at: "finalized" },
      );
      const resolved = info ? parseMultiaddrToUrl(new TextDecoder().decode(info.multiaddr)) : null;
      if (!resolved) {
        throw new Error(`provider ${opts.provider.address} has no resolvable HTTP endpoint`);
      }
      choice = { address: opts.provider.address, url: resolved };
      listedPrice = info?.settings?.price_per_byte;
    }
  } else {
    choice = await discoverAcceptingProvider(api, {
      maxBytes: opts.maxBytes,
      duration: opts.duration,
      readOpts: opts.readOpts,
      urlOverride: opts.urlOverride,
    });
  }

  // /negotiate requires price_per_byte and validates it against the provider's
  // listed price; default to the provider's current on-chain setting. The
  // nonce read is independent, so both run together.
  const [nonce, pricePerByte] = await Promise.all([
    getAgreementNonce(api, opts.owner),
    opts.pricePerByte ??
      listedPrice ??
      api.query.StorageProvider.Providers.getValue(
        choice.address,
        opts.readOpts ?? { at: "finalized" },
      ).then((info) => info?.settings?.price_per_byte ?? 1n),
  ]);

  const request: NegotiateRequest = {
    owner: opts.owner,
    max_bytes: opts.maxBytes,
    duration: opts.duration,
    price_per_byte: pricePerByte,
    nonce,
    bucket: null,
    replica_params: null,
  };
  const signedTerms = await negotiateTerms(choice.url, request, opts.fetchOpts);
  return { provider: { address: choice.address }, signedTerms };
}
