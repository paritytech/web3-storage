// SPDX-License-Identifier: Apache-2.0

/**
 * Provider discovery and checkpoint reads for UIs: every registered provider,
 * providers ranked against storage requirements, and a bucket's latest
 * checkpoint.
 */

import { type ParachainApi } from "./address.js";

export interface CheckpointInfo {
  mmrRoot: string;
  startSeq: bigint;
  leafCount: bigint;
  checkpointBlock: number;
}

/**
 * A registered provider, from the `StorageProviderApi.providers` runtime API.
 */
export interface AvailableProvider {
  account: string;
  multiaddr: string;
  stake: bigint;
  /** Free capacity per the chain; `undefined` = unlimited, not `0n` ("full"). */
  availableCapacity: bigint | undefined;
  maxCapacity: bigint;
  pricePerByte: bigint;
  minDuration: number;
  maxDuration: number;
  acceptingPrimary: boolean;
  /** Smallest agreement `max_bytes` the provider accepts; `0n` = no minimum. */
  minAgreementBytes: bigint;
  agreementsTotal: number;
}

/** A storage requirement a provider fails. */
export type IneligibleReason =
  | "NotAccepting"
  | "InsufficientCapacity"
  | "InsufficientStake"
  | "BelowMinAgreementBytes"
  | "PriceTooHigh"
  | "DurationMismatch";

export interface ProviderRequirements {
  bytesNeeded: bigint;
  minDuration: number;
  maxPricePerByte: bigint;
  primaryOnly: boolean;
}

/**
 * A registered provider checked against storage requirements by
 * `findMatchingProviders`.
 */
export interface RankedProvider extends AvailableProvider {
  committedBytes: bigint;
  replicaSyncPrice?: bigint;
  acceptingExtensions: boolean;
  registeredAt: number;
  agreementsExtended: number;
  agreementsNotExtended: number;
  agreementsBurned: number;
  /** Challenges resolved in the provider's favor (authorized + public tiers). */
  challengesDefended: number;
  challengesFailed: number;
  /** 0-100, computed on-chain by `ProviderStats::reputation`. */
  reputation: number;
  /** Every requirement the provider fails; empty means eligible. */
  ineligibleReasons: IneligibleReason[];
}

export interface QueryMatchingProvidersParams {
  query: ProviderRequirements;
  limit: number;
}

/**
 * `limit` for `findMatchingProviders` that returns every ranked provider.
 * It limits the ranked list only; the runtime reads are always paged.
 */
export const ALL_PROVIDERS = 0xffff_ffff;

/** Providers per `providers` runtime API call. The runtime clamps a larger limit to this. */
const PROVIDERS_PAGE = 256;

type ProviderPage = Awaited<ReturnType<ParachainApi["apis"]["StorageProviderApi"]["providers"]>>;

/**
 * Every registered provider, read page by page with the last account of a
 * page as the next `start_after`. A registration or removal between two pages
 * cannot skip or repeat a provider, so the pages need no common block.
 */
async function readAllProviders(
  api: ParachainApi,
  readOpts?: { at: "best" | "finalized" },
): Promise<ProviderPage> {
  const all: ProviderPage = [];
  for (;;) {
    const startAfter = all.at(-1)?.[0];
    const page = readOpts
      ? await api.apis.StorageProviderApi.providers(startAfter, PROVIDERS_PAGE, readOpts)
      : await api.apis.StorageProviderApi.providers(startAfter, PROVIDERS_PAGE);
    all.push(...page);
    if (page.length < PROVIDERS_PAGE) return all;
  }
}

/** Largest u128: a `maxPricePerByte` that excludes no provider. */
export const NO_PRICE_CAP = (1n << 128n) - 1n;

/** Most free capacity first; unlimited (`undefined`) sorts ahead of metered. */
export function byFreeCapacityDesc(a: AvailableProvider, b: AvailableProvider): number {
  if (a.availableCapacity === b.availableCapacity) return 0;
  if (a.availableCapacity === undefined) return -1;
  if (b.availableCapacity === undefined) return 1;
  return b.availableCapacity > a.availableCapacity ? 1 : -1;
}

/** Every registered provider, most free capacity first. */
export async function listProviders(api: ParachainApi): Promise<AvailableProvider[]> {
  const page = await readAllProviders(api);

  const providers: AvailableProvider[] = page.map(([account, info]) => ({
    account,
    multiaddr: new TextDecoder().decode(info.multiaddr),
    stake: info.stake,
    // The chain already computed this; `null` is its "unlimited".
    availableCapacity:
      info.available_capacity == null ? undefined : BigInt(info.available_capacity),
    maxCapacity: BigInt(info.max_capacity),
    pricePerByte: info.price_per_byte,
    minDuration: info.min_duration,
    maxDuration: info.max_duration,
    acceptingPrimary: info.accepting_primary,
    minAgreementBytes: info.min_agreement_bytes,
    agreementsTotal: info.stats.agreements_total,
  }));

  providers.sort(byFreeCapacityDesc);

  return providers;
}

const U64_MAX = (1n << 64n) - 1n;
const U128_MAX = (1n << 128n) - 1n;

/** Every requirement in `req` that the provider fails, in a fixed order. */
export function providerIneligibleReasons(
  p: Omit<RankedProvider, "ineligibleReasons">,
  req: ProviderRequirements,
  minStakePerByte: bigint,
): IneligibleReason[] {
  const reasons: IneligibleReason[] = [];
  const accepting = req.primaryOnly
    ? p.acceptingPrimary
    : p.acceptingPrimary || p.replicaSyncPrice !== undefined;
  if (!accepting) reasons.push("NotAccepting");

  const newCommitted = p.committedBytes + req.bytesNeeded;
  const overflows = newCommitted > U64_MAX;
  if (overflows || (p.maxCapacity > 0n && newCommitted > p.maxCapacity)) {
    reasons.push("InsufficientCapacity");
  }
  const requiredStake = minStakePerByte * newCommitted;
  if (overflows || requiredStake > U128_MAX || p.stake < requiredStake) {
    reasons.push("InsufficientStake");
  }

  if (req.bytesNeeded < p.minAgreementBytes) reasons.push("BelowMinAgreementBytes");
  if (p.pricePerByte > req.maxPricePerByte) reasons.push("PriceTooHigh");
  if (req.minDuration < p.minDuration || req.minDuration > p.maxDuration) {
    reasons.push("DurationMismatch");
  }
  return reasons;
}

/** Eligible providers first, then cheapest, then most free capacity. */
export function rankProviders(
  providers: Omit<RankedProvider, "ineligibleReasons">[],
  req: ProviderRequirements,
  minStakePerByte: bigint,
): RankedProvider[] {
  return providers
    .map((p) => ({ ...p, ineligibleReasons: providerIneligibleReasons(p, req, minStakePerByte) }))
    .sort((a, b) => {
      const eligibility = Number(a.ineligibleReasons.length > 0) - Number(b.ineligibleReasons.length > 0);
      if (eligibility !== 0) return eligibility;
      if (a.pricePerByte !== b.pricePerByte) return a.pricePerByte < b.pricePerByte ? -1 : 1;
      return byFreeCapacityDesc(a, b);
    });
}

/**
 * Every registered provider checked against `query` and ranked by
 * `rankProviders`, first `limit` only.
 */
export async function findMatchingProviders(
  api: ParachainApi,
  query: ProviderRequirements,
  limit: number,
  readOpts: { at: "best" | "finalized" } = { at: "finalized" },
): Promise<RankedProvider[]> {
  const [page, minStakePerByte] = await Promise.all([
    readAllProviders(api, readOpts),
    api.constants.StorageProvider.MinStakePerByte(),
  ]);

  const providers = page.map(([account, info]) => ({
    account,
    multiaddr: new TextDecoder().decode(info.multiaddr),
    stake: info.stake,
    // The chain already computed this; `null` is its "unlimited".
    availableCapacity:
      info.available_capacity == null ? undefined : BigInt(info.available_capacity),
    maxCapacity: BigInt(info.max_capacity),
    committedBytes: BigInt(info.committed_bytes),
    pricePerByte: info.price_per_byte,
    minDuration: info.min_duration,
    maxDuration: info.max_duration,
    acceptingPrimary: info.accepting_primary,
    minAgreementBytes: BigInt(info.min_agreement_bytes),
    replicaSyncPrice: info.replica_sync_price ?? undefined,
    acceptingExtensions: info.accepting_extensions,
    registeredAt: info.stats.registered_at,
    agreementsTotal: info.stats.agreements_total,
    agreementsExtended: info.stats.agreements_extended,
    agreementsNotExtended: info.stats.agreements_not_extended,
    agreementsBurned: info.stats.agreements_burned,
    challengesDefended:
      info.stats.challenges_received_authorized + info.stats.challenges_received_public,
    challengesFailed: info.stats.challenges_failed,
    reputation: info.stats.reputation,
  }));

  return rankProviders(providers, query, minStakePerByte).slice(0, limit);
}

/** The bucket's latest checkpoint, or `null` before the first one. */
export async function getCheckpointInfo(api: ParachainApi, bucketId: bigint): Promise<CheckpointInfo | null> {
  const bucket = await api.query.StorageProvider.Buckets.getValue(bucketId);
  if (!bucket) throw new Error(`Bucket ${bucketId} not found`);

  const snapshot = bucket.snapshot;
  if (!snapshot) return null;

  return {
    mmrRoot: snapshot.commitment.mmr_root,
    startSeq: snapshot.commitment.start_seq,
    leafCount: snapshot.commitment.leaf_count,
    checkpointBlock: snapshot.checkpoint_block,
  };
}
