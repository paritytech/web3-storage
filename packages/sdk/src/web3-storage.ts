// SPDX-License-Identifier: Apache-2.0

/**
 * Web3Storage: one handle over a chain connection. It creates buckets and
 * manages their members on chain, finds each bucket's provider, and opens a
 * bucket as a file-system tree (`drive`) or as S3-style objects (`objects`).
 * Everything here can also be done with the storage and storage-formats functions
 * directly.
 */

import type { PolkadotClient } from "polkadot-api";
import { createLimiter, type SignedTerms } from "@web3-storage/core";
import {
  connect,
  createBucketWithPrimary,
  getBucketInfos,
  getProviderAgreement,
  getProviderNodeInfo,
  listMemberBuckets,
  parachainApi,
  ProviderUrlResolver,
  readAtOneBlock,
  removeMember,
  resolveCreationTerms,
  setMember,
  syncSs58Prefix,
  type BucketInfo,
  type ChainSigner,
  type MemberRole,
  type ParachainApi,
  type ProviderAgreement,
  type ProviderChoice,
  type SubmitOpts,
  type TxStatusListener,
  type Visibility,
  type WaitOpts,
} from "@web3-storage/storage";
import { FsTree, S3Bucket, providerBlobStore, type WriteQueue } from "@web3-storage/storage-formats";

export interface Web3StorageOptions {
  /** The chain client. The caller closes it. */
  client: PolkadotClient;
  signer?: ChainSigner | null;
  /** Provider URL for every bucket instead of the on-chain endpoint (dev, tests). */
  providerUrl?: string;
  /** `fetch` for provider requests (tests). */
  fetch?: typeof fetch;
  /** Tx progress listener. Default null (silent): apps drive their own UI. */
  onStatus?: TxStatusListener | null;
  /** Chain read view. Default "finalized"; tests pass "best". */
  readOpts?: { at: "best" | "finalized" };
  /** When a submitted transaction counts as done. Default "finalized"; tests pass "best". */
  submitMode?: "best" | "finalized";
}

/** Options of {@link Web3Storage.createBucket}. */
export interface CreateBucketOptions {
  /** Bytes the agreement covers: the negotiated terms' `max_bytes`. */
  maxCapacity: bigint;
  /** Agreement duration in blocks: the negotiated terms' `duration`. */
  duration: number;
  /** Provider to negotiate with; the first accepting provider when omitted. */
  provider?: ProviderChoice;
  /** Terms already negotiated: skips `/negotiate`. Requires `provider.address`. */
  signedTerms?: SignedTerms;
  /** Read visibility of the bucket (default Private). */
  visibility?: Visibility;
}

export class Web3Storage {
  readonly api: ParachainApi;
  private currentSigner: ChainSigner | null;
  private readonly providers: ProviderUrlResolver;
  private readonly providerUrl?: string;
  private readonly fetchImpl?: typeof fetch;
  private readonly onStatus: TxStatusListener | null;
  private readonly readOpts: { at: "best" | "finalized" };
  private readonly submitMode: "best" | "finalized";
  private readonly client: PolkadotClient;
  /** True when {@link connect} opened `client`; {@link disconnect} then closes it. */
  private ownsClient = false;
  /** One write queue per bucket, shared by every tree this instance opens. */
  private readonly writeQueues = new Map<bigint, WriteQueue>();
  /** The provider's agreement per bucket, as {@link drive} resolved it. */
  private readonly agreements = new Map<bigint, ProviderAgreement>();

  constructor(opts: Web3StorageOptions) {
    this.client = opts.client;
    this.api = parachainApi(opts.client);
    this.currentSigner = opts.signer ?? null;
    this.providerUrl = opts.providerUrl;
    this.fetchImpl = opts.fetch;
    this.onStatus = opts.onStatus ?? null;
    this.readOpts = opts.readOpts ?? { at: "finalized" };
    this.submitMode = opts.submitMode ?? "finalized";
    this.providers = new ProviderUrlResolver(this.api, opts.providerUrl, this.readOpts);
  }

  /**
   * Connect to `chainWs` and adopt the runtime's SS58 prefix for address
   * rendering (`syncSs58: false` skips it, e.g. before the chain produces
   * blocks). {@link disconnect} closes the connection.
   */
  static async connect(
    chainWs: string,
    opts: Omit<Web3StorageOptions, "client"> & { syncSs58?: boolean } = {},
  ): Promise<Web3Storage> {
    const { papi, api } = connect(chainWs);
    if (opts.syncSs58 !== false) await syncSs58Prefix(api);
    const w3s = new Web3Storage({ ...opts, client: papi });
    w3s.ownsClient = true;
    return w3s;
  }

  get signer(): ChainSigner | null {
    return this.currentSigner;
  }

  setSigner(signer: ChainSigner | null): void {
    this.currentSigner = signer;
  }

  // ── Buckets (chain) ─────────────────────────────────────────────────────

  /**
   * Create a bucket with one primary agreement: pick a provider
   * (`opts.provider` or the first accepting one), POST `/negotiate` for signed
   * terms unless `opts.signedTerms` is given, then submit
   * `create_bucket_with_primary`. The signer becomes the bucket's admin.
   */
  async createBucket(opts: CreateBucketOptions): Promise<{ bucketId: bigint; provider: string }> {
    const signer = this.requireSigner();
    const { provider, signedTerms } = await resolveCreationTerms(this.api, {
      owner: signer.address,
      maxBytes: opts.maxCapacity,
      duration: opts.duration,
      provider: opts.provider,
      signedTerms: opts.signedTerms,
      urlOverride: this.providerUrl,
      readOpts: this.readOpts,
      fetchOpts: this.fetchImpl ? { fetchImpl: this.fetchImpl } : {},
    });
    const { bucketId } = await createBucketWithPrimary(this.api, signer, provider, signedTerms, {
      ...this.submitOpts(),
      visibility: opts.visibility,
    });
    return { bucketId, provider: provider.address };
  }

  async getBucket(bucketId: bigint): Promise<BucketInfo | null> {
    const [info] = await this.readBuckets((at) => getBucketInfos(this.api, [bucketId], at));
    return info ?? null;
  }

  /**
   * Every bucket `account` (default: the signer) is a member of. The chain
   * does not record which buckets contain a file system or objects, so this
   * lists all of them.
   */
  listBuckets(account?: string): Promise<BucketInfo[]> {
    const member = account ?? this.requireSigner().address;
    return this.readBuckets((at) => listMemberBuckets(this.api, member, at));
  }

  /** Add `account` to the bucket with `role`, or change its role. Needs Admin. */
  async setMember(bucketId: bigint, account: string, role: MemberRole): Promise<void> {
    await setMember(this.api, this.requireSigner(), bucketId, { address: account }, role, this.submitOpts());
  }

  /** Remove `account` from the bucket. Needs Admin. */
  async removeMember(bucketId: bigint, account: string): Promise<void> {
    await removeMember(this.api, this.requireSigner(), bucketId, { address: account }, this.submitOpts());
  }

  // ── Providers ───────────────────────────────────────────────────────────

  /** HTTP URL of the bucket's primary provider. Cached per bucket. */
  getProviderUrl(bucketId: bigint): Promise<string> {
    return this.providers.get(bucketId);
  }

  invalidateProviderUrl(bucketId?: bigint): void {
    this.providers.invalidate(bucketId);
    if (bucketId !== undefined) this.agreements.delete(bucketId);
    else this.agreements.clear();
  }

  /** Wait until the bucket has a primary provider, then return its URL. */
  waitForProvider(bucketId: bigint, opts?: WaitOpts): Promise<string> {
    // The resolver reads the provider again, so its agreement is read again too.
    this.agreements.delete(bucketId);
    return this.providers.waitForProvider(bucketId, opts);
  }

  // ── Data (provider) ─────────────────────────────────────────────────────

  /**
   * The bucket's file-system tree on its primary provider. The tree uses the
   * signer set when it was opened: writes need one with Writer or Admin, and
   * reads of a private bucket need Reader. Writes through every tree and
   * object view of one bucket from this instance run one at a time. Rejects
   * if the bucket is not on chain, has no primary provider, or the provider
   * has no agreement on it. A write rejects when its commitment is void
   * (`checkCommit`).
   */
  async drive(bucketId: bigint, opts: { signal?: AbortSignal } = {}): Promise<FsTree> {
    const provider = await this.providers.getProvider(bucketId);
    const http = { fetch: this.fetchImpl, signal: opts.signal };
    const agreement = await this.providerAgreement(bucketId, provider, http);
    return new FsTree(providerBlobStore(provider.url, bucketId, this.currentSigner, agreement, http), {
      writes: this.writeQueue(bucketId),
    });
  }

  /**
   * The agreement of `provider` on the bucket: the agreement id and the
   * provider's public key, read from chain. The account is the one the chain
   * resolved the endpoint from. With the `providerUrl` override there is no
   * chain lookup, and the node names its account in `GET /info`. Cached per
   * bucket.
   */
  private async providerAgreement(
    bucketId: bigint,
    provider: { url: string; account?: string },
    http: { fetch?: typeof fetch; signal?: AbortSignal },
  ): Promise<ProviderAgreement> {
    const cached = this.agreements.get(bucketId);
    if (cached) return cached;
    const account = provider.account ?? (await getProviderNodeInfo(provider.url, http)).provider_id;
    if (!account) throw new Error(`Provider ${provider.url} does not report its account in /info`);
    // Best block: `waitForProvider` resolves the provider there, and a
    // finalized read can lag the agreement it observed.
    const agreement = await getProviderAgreement(this.api, bucketId, account, { at: "best" });
    this.agreements.set(bucketId, agreement);
    return agreement;
  }

  /** The bucket's S3-style objects, stored in its file-system tree. */
  async objects(bucketId: bigint, opts: { signal?: AbortSignal } = {}): Promise<S3Bucket> {
    return new S3Bucket(await this.drive(bucketId, opts));
  }

  /** Close the chain connection opened by {@link connect}. */
  disconnect(): void {
    if (this.ownsClient) this.client.destroy();
  }

  /** Runs `read` with every request at one block of the read view. */
  private readBuckets<T>(read: (readOpts: { at: string; signal: AbortSignal }) => Promise<T>): Promise<T> {
    return readAtOneBlock(this.client, this.readOpts.at, read);
  }

  private writeQueue(bucketId: bigint): WriteQueue {
    let queue = this.writeQueues.get(bucketId);
    if (!queue) {
      queue = createLimiter(1);
      this.writeQueues.set(bucketId, queue);
    }
    return queue;
  }

  private requireSigner(): ChainSigner {
    if (!this.currentSigner) throw new Error("Signer not set");
    return this.currentSigner;
  }

  private submitOpts(): SubmitOpts {
    return { mode: this.submitMode, retryStale: 0, onStatus: this.onStatus };
  }
}
