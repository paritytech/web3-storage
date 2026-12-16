// SPDX-License-Identifier: GPL-3.0-only

/**
 * S3 Client — s3-ui's thin adapter over the SDK's Web3Storage + storage pallet
 * wrappers, mirroring drive-ui's DriveClient. Everything chain/HTTP-mechanical
 * (bucket/object ops, tx submission, provider resolution + caching, retry,
 * request signing, the negotiate→establish flow, MultiSignature encoding)
 * lives in @web3-storage/sdk. What stays here is app-shaped: the mutable
 * api/signer lifecycle the RxJS state layer drives, the UI view types, and the
 * reads/subscriptions the SDK does not model (provider discovery via the
 * `find_matching_providers` runtime API, checkpoint/challenge state).
 */

import { Subscription } from "rxjs";
import { parachain } from "@polkadot-api/descriptors";
import { getSs58AddressInfo } from "@polkadot-api/substrate-bindings";
import {
  buildSignedTermsArgs,
  getMmrProof,
  hexToBytes,
  leafChunkCount,
  negotiateTerms,
  parseMultiaddrToUrl,
  requireOneEvent,
  resolveExpiredChallenge as resolveExpiredChallengeTx,
  getBucketVisibility as getBucketVisibilityQuery,
  setBucketVisibility as setBucketVisibilityTx,
  submitTx,
  toSs58,
  type ChainSigner,
  type Keypair,
  type NegotiateRequest,
  type SignedTerms,
  type Visibility,
  Web3Storage,
  type BucketInfo,
  type BucketMember,
  type MemberRole,
  findMatchingProviders,
  getCheckpointInfo,
  listProviders,
  type AvailableProvider,
  type CheckpointInfo,
  type MatchingProviders,
  type QueryMatchingProvidersParams,
} from "@web3-storage/sdk";

export type { AvailableProvider, CheckpointInfo, MatchingProviders, QueryMatchingProvidersParams };
import type { ParachainApi } from "@/state/chain.state";

export type Signer = ChainSigner["signer"];

// Re-export the SDK negotiate primitives + types the create-bucket components
// (NewBucketDialog, ProviderPickerPanel) and the state layer import from here.
export { buildSignedTermsArgs, negotiateTerms };
export type { BucketInfo, BucketMember, MemberRole, NegotiateRequest, SignedTerms, Visibility };

/** `parseMultiaddrToHttp` is the SDK's `parseMultiaddrToUrl` under the old name. */
export const parseMultiaddrToHttp = parseMultiaddrToUrl;

/** SS58 address validity — not in the SDK; a thin substrate-bindings wrapper. */
export function isValidSs58(address: string): boolean {
  return getSs58AddressInfo(address).isValid;
}

// ── View types (UI-shaped; buckets use the SDK's `BucketInfo` as is) ─────────

export interface S3ObjectInfo {
  key: string;
  size: number;
  lastModified: number;
}

export interface UploadResult {
  cid: string;
  size: number;
}

export interface ChallengeResult {
  challengeId: { deadline: number; index: number };
  respondBy: number;
}

/** Largest page the `provider_challenges` runtime API returns. */
const CHALLENGES_PAGE_LIMIT = 256;

export interface OpenChallenge {
  deadline: number;
  index: number;
  bucketId: bigint;
  provider: string;
  challenger: string;
  leafIndex: bigint;
  chunkIndex: bigint;
  deposit: bigint;
}

export interface ChallengeDefenseResult {
  challengeId: { deadline: number; index: number };
  provider: string;
  responseTimeBlocks: number;
  challengerCost: bigint;
  providerCost: bigint;
  blockNumber: number;
  blockHash: string;
}

export interface ChallengeSlashResult {
  challengeId: { deadline: number; index: number };
  provider: string;
  slashedAmount: bigint;
  blockNumber: number;
  blockHash: string;
}

export interface ChallengeCancelResult {
  challengeId: { deadline: number; index: number };
  bucketId: bigint;
  provider: string;
  challenger: string;
  deposit: bigint;
  blockNumber: number;
  blockHash: string;
}

// ── S3Client class ────────────────────────────────────────────────────────────

export class S3Client {
  private api: ParachainApi | null = null;
  private signer: Signer | null = null;
  private signerAddress: string | null = null;
  private keypair: Keypair | null = null;
  private owner: ChainSigner | null = null;
  private w3s: Web3Storage | null = null;

  private rebuild(): void {
    if (!this.api) {
      this.w3s = null;
      this.owner = null;
      return;
    }
    let chainSigner: ChainSigner | null = null;
    if (this.signer && this.signerAddress) {
      chainSigner = {
        signer: this.signer,
        address: this.signerAddress,
        publicKey: this.signer.publicKey,
        keypair: this.keypair ?? undefined,
      };
    }
    this.owner = chainSigner;
    this.w3s = new Web3Storage({ api: this.api, signer: chainSigner });
  }

  setApi(api: ParachainApi | null): void {
    if (api !== this.api) {
      this.api = api;
      this.rebuild();
    }
  }

  setSigner(
    signer: Signer | null,
    address: string | null,
    keypair: Keypair | null,
  ): void {
    this.signer = signer;
    this.signerAddress = address;
    this.keypair = keypair;
    this.rebuild();
  }

  hasApi(): boolean {
    return this.api !== null;
  }

  hasSigner(): boolean {
    return this.signer !== null && this.signerAddress !== null;
  }

  getSignerAddress(): string | null {
    return this.signerAddress;
  }

  private requireApi(): ParachainApi {
    if (!this.api) throw new Error("Not connected to chain");
    return this.api;
  }

  private requireW3s(): Web3Storage {
    if (!this.w3s) throw new Error("Not connected to chain");
    return this.w3s;
  }

  private requireOwner(): ChainSigner {
    if (!this.owner) throw new Error("Signer not set");
    return this.owner;
  }

  // ── Provider resolution (delegated to the SDK's resolver + cache) ───────────

  getProviderUrl(bucketId: bigint): Promise<string> {
    return this.requireW3s().getProviderUrl(bucketId);
  }

  invalidateProviderUrl(bucketId: bigint): void {
    this.w3s?.invalidateProviderUrl(bucketId);
  }

  // ── S3 Bucket operations (on-chain, via the SDK's Web3Storage) ─────────────

  /**
   * Redeem provider-signed terms in `create_bucket_with_primary`
   * (negotiate→establish). The terms are pre-negotiated by the create-bucket
   * UI. Returns the new bucket id.
   */
  async createBucket(
    providerAccount: string,
    providerUrl: string,
    signed: SignedTerms,
    visibility?: Visibility,
  ): Promise<bigint> {
    const { bucketId } = await this.requireW3s().createBucket({
      maxCapacity: BigInt(signed.terms.max_bytes),
      duration: signed.terms.duration,
      provider: { address: providerAccount, url: providerUrl },
      signedTerms: signed,
      visibility,
    });
    return bucketId;
  }

  /** Every bucket the signer is a member of (`StorageProvider.MemberBuckets`). */
  async listBuckets(): Promise<BucketInfo[]> {
    return this.requireW3s().listBuckets();
  }

  // ── S3 Object operations (the bucket's own tree, via the SDK's S3Bucket) ────

  async putObject(
    bucketId: bigint,
    key: string,
    data: Uint8Array,
    options?: { signal?: AbortSignal },
  ): Promise<UploadResult> {
    const objects = await this.requireW3s().objects(bucketId, { signal: options?.signal });
    const result = await objects.putObject(key, data);
    return { cid: result.cid, size: result.size };
  }

  /** Download an object by key. The SDK checks the content against the bucket's tree. */
  async getObject(bucketId: bigint, key: string): Promise<Uint8Array> {
    const bucketObjects = await this.requireW3s().objects(bucketId);
    const { data } = await bucketObjects.getObject(key);
    return data;
  }

  /**
   * Every object whose key starts with `prefix`, in key order, from one
   * read of the bucket's tree (paging would read the tree once per page
   * and could mix two bucket roots).
   */
  async listObjects(bucketId: bigint, prefix?: string): Promise<S3ObjectInfo[]> {
    const bucketObjects = await this.requireW3s().objects(bucketId);
    const { objects } = await bucketObjects.listAllObjects({ prefix });
    return objects.map((o) => ({
      key: o.key,
      size: o.size,
      lastModified: o.lastModified,
    }));
  }

  async deleteObject(bucketId: bigint, key: string): Promise<void> {
    const bucketObjects = await this.requireW3s().objects(bucketId);
    await bucketObjects.deleteObject(key);
  }

  // ── Members ─────────────────────────────────────────────────────────────────

  async getBucketMembers(bucketId: bigint): Promise<BucketMember[]> {
    const info = await this.requireW3s().getBucket(bucketId);
    if (!info) throw new Error(`Bucket ${bucketId} not found`);
    return info.members;
  }

  addMember(bucketId: bigint, account: string, role: MemberRole): Promise<void> {
    return this.requireW3s().setMember(bucketId, account, role);
  }

  removeMember(bucketId: bigint, account: string): Promise<void> {
    return this.requireW3s().removeMember(bucketId, account);
  }

  async getBucketVisibility(bucketId: bigint): Promise<Visibility> {
    return getBucketVisibilityQuery(this.requireApi(), bucketId);
  }

  async setBucketVisibility(bucketId: bigint, visibility: Visibility): Promise<void> {
    await setBucketVisibilityTx(this.requireApi(), this.requireOwner(), bucketId, visibility);
  }

  // ── Provider discovery (UI-side; the `providers` and
  // `find_matching_providers` runtime APIs — not modelled by the SDK) ─────────

  /** Every registered provider, most free capacity first. */
  listAvailableProviders(): Promise<AvailableProvider[]> {
    return listProviders(this.requireApi());
  }

  /** Providers scored against storage requirements, best match first. */
  queryMatchingProviders(
    query: QueryMatchingProvidersParams["query"],
    limit: QueryMatchingProvidersParams["limit"],
  ): Promise<MatchingProviders[]> {
    return findMatchingProviders(this.requireApi(), query, limit);
  }

  // ── Checkpoint (chain-state read) ────────────────────────────────────────

  getCheckpointInfo(bucketId: bigint): Promise<CheckpointInfo | null> {
    return getCheckpointInfo(this.requireApi(), bucketId);
  }

  // ── Challenge (write via SDK submitTx; reads/subscriptions are chain queries) ─

  async getBucketProviders(bucketId: bigint): Promise<string[]> {
    const api = this.requireApi();
    const bucket = await api.query.StorageProvider.Buckets.getValue(bucketId);
    if (!bucket) throw new Error(`Bucket ${bucketId} not found`);
    const providers: string[] = bucket.primary_providers ?? [];
    if (providers.length === 0) {
      throw new Error(`Bucket ${bucketId} has no primary providers`);
    }
    return providers;
  }

  /**
   * Open a checkpoint challenge against a provider. The chain submission
   * (finalized — the challenge id must survive to the response) goes through
   * the SDK's `submitTx`; we extract `respond_by` ourselves because the storage package's
   * `challengeCheckpoint` wrapper returns only the id and forces chunk 0.
   */
  async challengeCheckpoint(
    bucketId: bigint,
    provider: string,
    leafIndex: bigint,
    chunkIndex: bigint,
  ): Promise<ChallengeResult> {
    const api = this.requireApi();
    const result = await submitTx(
      api.tx.StorageProvider.challenge_checkpoint({
        bucket_id: bucketId,
        provider,
        target: { leaf_index: leafIndex, chunk_index: chunkIndex },
      }),
      this.requireOwner().signer,
      { label: "challenge_checkpoint", mode: "finalized" },
    );

    const created = requireOneEvent(
      result.events,
      api.event.StorageProvider.ChallengeCreated,
      "ChallengeCreated",
    );
    return {
      challengeId: { deadline: created.challenge_id.deadline, index: created.challenge_id.index },
      respondBy: created.respond_by,
    };
  }

  /**
   * Cancel an open challenge this account created. Finalized mode so the
   * open-challenges refresh that follows does not return it.
   */
  async cancelChallenge(challengeId: { deadline: number; index: number }): Promise<void> {
    const api = this.requireApi();
    await submitTx(
      api.tx.StorageProvider.cancel_challenge({ challenge_id: challengeId }),
      this.requireOwner().signer,
      { label: "cancel_challenge", mode: "finalized" },
    );
  }

  /** Chunk count of leaf `leafIndex`, counted from `checkpoint.startSeq`, of `checkpoint`. */
  async getLeafChunkCount(bucketId: bigint, checkpoint: CheckpointInfo, leafIndex: bigint): Promise<number> {
    const providerUrl = await this.getProviderUrl(bucketId);
    const commitment = { ...checkpoint, mmrRoot: hexToBytes(checkpoint.mmrRoot) };
    // Reader-gated on private buckets — sign as the connected owner.
    const { leaf } = await getMmrProof(providerUrl, bucketId, commitment, leafIndex, { signer: this.requireOwner() });
    return leafChunkCount({ leaf_version: leaf.leafVersion, data_size: leaf.dataSize });
  }

  /** Slash the provider of a challenge that expired unanswered; anyone may call it. */
  async resolveExpiredChallenge(
    challengeId: { deadline: number; index: number },
  ): Promise<ChallengeSlashResult> {
    const api = this.requireApi();
    const result = await resolveExpiredChallengeTx(api, this.requireOwner(), challengeId, {
      mode: "finalized",
    });
    if (result.type !== "finalized") {
      throw new Error("resolve_expired_challenge did not finalize");
    }
    const slashed = requireOneEvent(
      result.events,
      api.event.StorageProvider.ChallengeSlashed,
      "ChallengeSlashed",
    );
    return {
      challengeId: { deadline: slashed.challenge_id.deadline, index: slashed.challenge_id.index },
      provider: slashed.provider,
      slashedAmount: slashed.slashed_amount,
      blockNumber: result.block.number,
      blockHash: result.block.hash,
    };
  }

  async isChallengeActive(challengeId: { deadline: number; index: number }): Promise<boolean> {
    const api = this.requireApi();
    const entry = await api.query.StorageProvider.Challenges.getValue(
      challengeId.deadline,
      challengeId.index,
    );
    return entry !== undefined;
  }

  /**
   * Every challenge on `bucketId`, open and expired, read through
   * `provider_challenges` once per provider with an agreement on the bucket.
   * All reads use the block `at`, so a challenge is on exactly one page.
   */
  async getOpenChallenges(bucketId: bigint, at: string = "finalized"): Promise<OpenChallenge[]> {
    const api = this.requireApi();
    const agreements = await api.apis.StorageProviderApi.bucket_agreements(bucketId, { at });
    const result: OpenChallenge[] = [];

    for (const agreement of agreements) {
      const provider = toSs58(agreement.provider);
      let startAfter: { deadline: number; index: number } | undefined;
      for (;;) {
        const page = await api.apis.StorageProviderApi.provider_challenges(
          provider,
          startAfter,
          CHALLENGES_PAGE_LIMIT,
          { at },
        );
        for (const c of page) {
          if (c.bucket_id !== bucketId) continue;
          result.push({
            deadline: c.deadline,
            index: c.index,
            bucketId: c.bucket_id,
            provider,
            challenger: toSs58(c.challenger),
            leafIndex: c.target.leaf_index,
            chunkIndex: c.target.chunk_index,
            deposit: c.deposit,
          });
        }
        if (page.length < CHALLENGES_PAGE_LIMIT) break;
        const last = page[page.length - 1]!;
        startAfter = { deadline: last.deadline, index: last.index };
      }
    }

    return result.sort((a, b) => a.deadline - b.deadline || a.index - b.index);
  }

  /** Report the outcome events of the challenge `challengeId`. */
  watchChallengeOutcome(
    challengeId: { deadline: number; index: number },
    onDefended: (result: ChallengeDefenseResult) => void,
    onSlashed: (result: ChallengeSlashResult) => void,
    onCancelled: (result: ChallengeCancelResult) => void,
  ): () => void {
    const api = this.requireApi();
    const sub = new Subscription();
    const isWatched = (id: { deadline: number; index: number }) =>
      id.deadline === challengeId.deadline && id.index === challengeId.index;

    sub.add(
      api.event.StorageProvider.ChallengeDefended.watch().subscribe({
        next: ({ block, events }) => {
          for (const ev of events) {
            const p = ev.payload;
            if (!isWatched(p.challenge_id)) continue;
            onDefended({
              challengeId: { deadline: p.challenge_id.deadline, index: p.challenge_id.index },
              provider: p.provider,
              responseTimeBlocks: p.response_time_blocks,
              challengerCost: p.challenger_cost,
              providerCost: p.provider_cost,
              blockNumber: block.number,
              blockHash: block.hash,
            });
          }
        },
        error: () => {},
      }),
    );

    sub.add(
      api.event.StorageProvider.ChallengeSlashed.watch().subscribe({
        next: ({ block, events }) => {
          for (const ev of events) {
            const p = ev.payload;
            if (!isWatched(p.challenge_id)) continue;
            onSlashed({
              challengeId: { deadline: p.challenge_id.deadline, index: p.challenge_id.index },
              provider: p.provider,
              slashedAmount: p.slashed_amount,
              blockNumber: block.number,
              blockHash: block.hash,
            });
          }
        },
        error: () => {},
      }),
    );

    sub.add(
      api.event.StorageProvider.ChallengeCancelled.watch().subscribe({
        next: ({ block, events }) => {
          for (const ev of events) {
            const p = ev.payload;
            if (!isWatched(p.challenge_id)) continue;
            onCancelled({
              challengeId: { deadline: p.challenge_id.deadline, index: p.challenge_id.index },
              bucketId: BigInt(p.bucket_id),
              provider: p.provider,
              challenger: p.challenger,
              deposit: p.deposit,
              blockNumber: block.number,
              blockHash: block.hash,
            });
          }
        },
        error: () => {},
      }),
    );

    return () => sub.unsubscribe();
  }
}

export { parachain };
