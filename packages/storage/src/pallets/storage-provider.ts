// SPDX-License-Identifier: Apache-2.0

/**
 * Thin typed wrappers around the StorageProvider pallet extrinsics. Each
 * submits at in-block inclusion (see tx.ts) and extracts what callers need
 * from the tx result's events. The challenge creators are the documented
 * exception: they finalize, because a challenge id embeds its creation block
 * and a best-block reorg would invalidate it before the response lands.
 */

import { Enum } from "polkadot-api";

import type { MmrCommitment, SignedTerms } from "@web3-storage/core";
import { signedTermsBucketId } from "@web3-storage/papi";

export { signedTermsBucketId };

import { verifyConsistencyProof } from "@web3-storage/core";
import { asHex, hexToBytes, parseMultiaddrToUrl, sameAddress, type ParachainApi } from "../address.js";
import {
  BaseSupersededError,
  decodeConsistencyProof,
  fetchCheckpointSignature,
  getProviderNodeInfo,
  parseMultiSignature,
  type ProviderAgreement,
  type ProviderCommit,
  type ProviderConsistencyProof,
} from "../provider-http.js";
import type { ChainSigner } from "../signers.js";
import { READ_OPTS, requireOneEvent, submitTx, submitTxFinalized, type SubmitOpts } from "../tx.js";

export async function registerProvider(
  api: ParachainApi,
  provider: ChainSigner,
  providerUrl: string,
  stake: bigint = 1_000_000_000_000_000n,
  opts: SubmitOpts = {},
) {
  const port = new URL(providerUrl).port;
  const multiaddr = new TextEncoder().encode(`/ip4/127.0.0.1/tcp/${port}`);
  return submitTx(
    api.tx.StorageProvider.register_provider({
      multiaddr,
      public_key: provider.publicKey,
      stake,
    }),
    provider.signer,
    { label: "register_provider", ...opts },
  );
}

export async function updateProviderSettings(
  api: ParachainApi,
  provider: ChainSigner,
  settings: any,
  opts: SubmitOpts = {},
) {
  return submitTx(
    api.tx.StorageProvider.update_provider_settings({ settings }),
    provider.signer,
    { label: "update_provider_settings", ...opts },
  );
}

/**
 * Ensure a provider is registered and configured to accept primary
 * agreements. Idempotent: safe to call when an earlier script on the same
 * chain already registered the provider — the registered `public_key` may
 * legitimately differ from the signer's account key (a non-sr25519 scheme,
 * or a distinct signing key), so no key equality is asserted. A key that
 * doesn't match the node's is caught authoritatively by the node itself:
 * `/negotiate` returns 503 `provider_key_mismatch` (#300 adds an explicit
 * intended-key parameter to registration helpers).
 */
export async function ensureProviderRegistered(
  api: ParachainApi,
  provider: ChainSigner,
  providerUrl: string,
  {
    pricePerByte = 1n,
    maxDuration = 100_000,
  }: { pricePerByte?: bigint; maxDuration?: number } = {},
  opts: SubmitOpts = {},
) {
  const existing = await api.query.StorageProvider.Providers.getValue(
    provider.address,
    READ_OPTS,
  );
  if (!existing) {
    console.log("  Registering provider", provider.address);
    await registerProvider(api, provider, providerUrl, undefined, opts);
  }
  // Always (re)apply settings so price/acceptance are correct for this run.
  await updateProviderSettings(
    api,
    provider,
    {
      min_duration: 10,
      max_duration: maxDuration,
      price_per_byte: pricePerByte,
      accepting_primary: true,
      replica_sync_price: undefined,
      accepting_extensions: true,
      max_capacity: 0n,
      min_agreement_bytes: 0n,
    },
    opts,
  );

  // The provider node keeps its chain state (signing key, registered
  // settings) live from finalized blocks and rejects /negotiate with 503
  // ChainStateNotReady until it has synced. Wait for it to catch up to this
  // registration + price so the very next negotiate succeeds.
  const MAX_ATTEMPTS = 20; // 20 × 3s = 60s
  for (let attempt = 0; attempt < MAX_ATTEMPTS; attempt++) {
    const { readiness, provider_registration_info } = await getProviderNodeInfo(providerUrl);
    const priceSynced =
      readiness.provider_info_loaded &&
      provider_registration_info != null &&
      BigInt(provider_registration_info.settings.price_per_byte) === pricePerByte &&
      BigInt(provider_registration_info.settings.min_agreement_bytes) === 0n;
    if (readiness.signing_configured && priceSynced) return;
    await new Promise((resolve) => setTimeout(resolve, 3000));
  }
  throw new Error(
    `Provider node at ${providerUrl} did not sync this registration within ` +
      `${MAX_ATTEMPTS * 3}s (still reporting not-ready from /info)`,
  );
}

/**
 * Decode a provider-emitted signature — 0x-hex of a SCALE-encoded
 * `MultiSignature`, the wire format of every provider-node signing endpoint
 * (`/negotiate`, `/commit`, `/checkpoint-signature`) — into the PAPI Enum the
 * extrinsics expect, preserving the scheme tag.
 *
 * The variant value is a fixed `[u8; N]` — PAPI v2 takes it as `0x`-hex
 * (asHex), not a `Uint8Array`.
 */
export function decodeMultiSignature(sigHex: string) {
  const { scheme, signature } = parseMultiSignature(sigHex);
  return Enum(scheme as never, asHex(signature));
}

/**
 * `provider`'s agreement on `bucketId`, as the commit and commitment helpers
 * of the provider HTTP API take it: the agreement id, the chain's genesis
 * hash, the provider's registered public key, and {@link checkCommit} and
 * {@link getSnapshot} at `readOpts`. Throws when the provider has no agreement on
 * the bucket or is not registered.
 */
export async function getProviderAgreement(
  api: ParachainApi,
  bucketId: bigint,
  provider: string,
  readOpts: { at: "best" | "finalized" } = READ_OPTS,
): Promise<ProviderAgreement> {
  const [agreement, registration, genesisHash] = await Promise.all([
    api.query.StorageProvider.StorageAgreements.getValue(bucketId, provider, readOpts),
    api.query.StorageProvider.Providers.getValue(provider, readOpts),
    api.query.System.BlockHash.getValue(0, readOpts),
  ]);
  if (!agreement) throw new Error(`Provider ${provider} has no agreement on bucket ${bucketId}`);
  if (!registration) throw new Error(`Provider ${provider} is not registered`);
  return {
    agreementId: agreement.agreement_id,
    genesisHash: hexToBytes(genesisHash),
    providerPublicKey: registration.public_key,
    checkCommit: (commit) => checkCommit(api, bucketId, provider, commit, readOpts),
    snapshot: () => getSnapshot(api, bucketId, readOpts),
  };
}

/**
 * The bucket's on-chain snapshot, at the best block by default. A bucket
 * without a snapshot has the empty MMR at `start_seq` 0.
 */
export async function getSnapshot(
  api: ParachainApi,
  bucketId: bigint,
  readOpts: { at: "best" | "finalized" } = READ_OPTS,
): Promise<MmrCommitment> {
  const snapshot = (await api.query.StorageProvider.Buckets.getValue(bucketId, readOpts))?.snapshot?.commitment;
  if (!snapshot) return { mmrRoot: new Uint8Array(32), startSeq: 0n, leafCount: 0n };
  return { mmrRoot: hexToBytes(asHex(snapshot.mmr_root)), startSeq: snapshot.start_seq, leafCount: snapshot.leaf_count };
}

/**
 * The chain checks of a commit, at the best block by default. `provider`'s
 * agreement on the bucket must have the commit's agreement id and must not
 * have expired, and the commitment must have the `start_seq` of the bucket's
 * on-chain snapshot and at least its `leaf_count`. Throws otherwise: the
 * chain gives no guarantee for such a commitment. For the snapshot check it
 * throws a {@link BaseSupersededError} with the snapshot.
 */
export async function checkCommit(
  api: ParachainApi,
  bucketId: bigint,
  provider: string,
  commit: ProviderCommit,
  readOpts: { at: "best" | "finalized" } = READ_OPTS,
): Promise<void> {
  const [agreement, now, bucket] = await Promise.all([
    api.query.StorageProvider.StorageAgreements.getValue(bucketId, provider, readOpts),
    api.apis.StorageProviderApi.current_anchor_block(readOpts),
    api.query.StorageProvider.Buckets.getValue(bucketId, readOpts),
  ]);
  const id = commit.agreement_id;
  const voidCommitment = (reason: string) => new Error(`Void commitment for bucket ${bucketId}: ${reason}`);
  if (agreement?.agreement_id !== id) {
    throw voidCommitment(`the provider has no agreement ${id} on the bucket`);
  }
  if (now >= agreement.expires_at) {
    throw voidCommitment(
      `agreement ${id} expired at anchor block ${agreement.expires_at}, the current anchor block is ${now}`,
    );
  }
  const onChain = bucket?.snapshot?.commitment;
  // A bucket without a snapshot has the empty MMR at `start_seq` 0.
  const snapshot: MmrCommitment = onChain
    ? { mmrRoot: hexToBytes(asHex(onChain.mmr_root)), startSeq: onChain.start_seq, leafCount: onChain.leaf_count }
    : { mmrRoot: new Uint8Array(32), startSeq: 0n, leafCount: 0n };
  if (BigInt(commit.start_seq) !== snapshot.startSeq || BigInt(commit.leaf_count) < snapshot.leafCount) {
    throw new BaseSupersededError(
      snapshot,
      `Void commitment for bucket ${bucketId}: the commitment (start_seq ${commit.start_seq}, leaf_count ` +
        `${commit.leaf_count}) does not contain the on-chain snapshot (start_seq ${snapshot.startSeq}, ` +
        `leaf_count ${snapshot.leafCount})`,
    );
  }
}

/**
 * Read `owner`'s next expected agreement nonce — the value to pass as
 * `NegotiateRequest.nonce` when requesting a quote. Reads at the best block:
 * a finalized read can lag an owner's own just-redeemed agreement and hand
 * back a stale (already-consumed) nonce.
 */
export async function getAgreementNonce(api: ParachainApi, owner: string): Promise<bigint> {
  return api.query.StorageProvider.AgreementNonces.getValue(owner, READ_OPTS);
}

/**
 * Shape a provider's SignedTerms into the `{ provider, terms, sig }` argument
 * the quote-redeeming extrinsics expect.
 */
export function buildSignedTermsArgs(
  provider: ChainSigner | { address: string },
  signed: SignedTerms,
) {
  const sig = decodeMultiSignature(signed.signature);
  const bucketId = signedTermsBucketId(signed);
  const t = signed.terms;
  const terms = {
    owner: t.owner,
    max_bytes: BigInt(t.max_bytes),
    duration: t.duration,
    price_per_byte: BigInt(t.price_per_byte),
    valid_until: t.valid_until,
    nonce: BigInt(t.nonce),
    bucket:
      bucketId != null ? Enum("Existing" as never, bucketId) : Enum("New" as never),
    replica_params: t.replica_params
      ? {
          sync_balance: BigInt(t.replica_params.sync_balance),
          min_sync_interval: t.replica_params.min_sync_interval,
          // Always present on provider-signed terms (the runtime requires it);
          // the `?`-typed field is only optional for the negotiate *request*.
          sync_price: BigInt(t.replica_params.sync_price ?? 0),
        }
      : undefined,
  };
  return { provider: provider.address, terms, sig };
}

/**
 * Bucket read visibility. Wrappers that omit the choice default to
 * `"Private"` — the design's fail-safe rule: an unset choice protects data,
 * it does not expose it.
 */
export type Visibility = "Public" | "Private";

/**
 * Create an empty bucket with `client` as its sole admin. Add a primary with
 * {@link addPrimaryProvider}. `opts.minProviders` is how many
 * primary-provider signatures each checkpoint needs (default 1);
 * `opts.visibility` sets the bucket's read visibility (default Private).
 */
export async function createBucket(
  api: ParachainApi,
  client: ChainSigner,
  opts: SubmitOpts & { minProviders?: number; visibility?: Visibility } = {},
) {
  const result = await submitTx(
    api.tx.StorageProvider.create_bucket({
      min_providers: opts.minProviders ?? 1,
      visibility: Enum(opts.visibility ?? "Private"),
    }),
    client.signer,
    { label: "create_bucket", ...opts },
  );
  const created = requireOneEvent(
    result.events,
    api.event.StorageProvider.BucketCreated,
    "BucketCreated",
  );
  return { bucketId: created.bucket_id };
}

/**
 * Redeem provider-signed primary terms via `create_bucket_with_primary`:
 * creates the bucket and its first primary agreement in one transaction.
 * `signed` comes from {@link negotiateTerms} with no bucket, so the terms
 * name `BucketTarget::New`. `opts.visibility` sets the new bucket's read
 * visibility (default Private).
 */
export async function createBucketWithPrimary(
  api: ParachainApi,
  client: ChainSigner,
  provider: ChainSigner | { address: string },
  signed: SignedTerms,
  opts: SubmitOpts & { visibility?: Visibility } = {},
) {
  const result = await submitTx(
    api.tx.StorageProvider.create_bucket_with_primary({
      ...buildSignedTermsArgs(provider, signed),
      visibility: Enum(opts.visibility ?? "Private"),
    }),
    client.signer,
    { label: "create_bucket_with_primary", ...opts },
  );
  const created = requireOneEvent(
    result.events,
    api.event.StorageProvider.BucketCreated,
    "BucketCreated",
  );
  const established = requireOneEvent(
    result.events,
    api.event.StorageProvider.StorageAgreementEstablished,
    "StorageAgreementEstablished",
  );
  return {
    bucketId: created.bucket_id,
    provider: provider.address,
    expiresAt: established.expires_at,
  };
}

/**
 * Redeem provider-signed primary terms via `add_primary_provider`: adds a
 * primary to the existing bucket the terms name. Admin only. The new primary
 * has none of the bucket's data.
 */
export async function addPrimaryProvider(
  api: ParachainApi,
  admin: ChainSigner,
  provider: ChainSigner | { address: string },
  signed: SignedTerms,
  opts: SubmitOpts = {},
) {
  const bucketId = requireQuotedBucketId(signed, "add_primary_provider");
  const result = await submitTx(
    api.tx.StorageProvider.add_primary_provider({
      bucket_id: bucketId,
      ...buildSignedTermsArgs(provider, signed),
    }),
    admin.signer,
    { label: "add_primary_provider", ...opts },
  );
  const established = requireOneEvent(
    result.events,
    api.event.StorageProvider.StorageAgreementEstablished,
    "StorageAgreementEstablished",
  );
  return {
    bucketId,
    provider: provider.address,
    expiresAt: established.expires_at,
  };
}

/**
 * Redeem provider-signed replica terms via `add_replica_provider`: attaches a
 * replica agreement to the bucket the signed terms name, using the same
 * off-chain quote flow.
 */
export async function addReplicaProvider(
  api: ParachainApi,
  client: ChainSigner,
  provider: ChainSigner | { address: string },
  signed: SignedTerms,
  opts: SubmitOpts = {},
) {
  const bucketId = requireQuotedBucketId(signed, "add_replica_provider");
  const result = await submitTx(
    api.tx.StorageProvider.add_replica_provider({
      bucket_id: bucketId,
      ...buildSignedTermsArgs(provider, signed),
    }),
    client.signer,
    { label: "add_replica_provider", ...opts },
  );
  return requireOneEvent(
    result.events,
    api.event.StorageProvider.ReplicaAgreementEstablished,
    "ReplicaAgreementEstablished",
  );
}

/** The bucket id a quote names, for calls that only accept an existing one. */
function requireQuotedBucketId(signed: SignedTerms, call: string): bigint {
  const bucketId = signedTermsBucketId(signed);
  if (bucketId == null) {
    throw new Error(`${call} needs terms naming an existing bucket, got BucketTarget::New`);
  }
  return bucketId;
}

export async function setMember(
  api: ParachainApi,
  admin: ChainSigner,
  bucketId: bigint,
  member: ChainSigner | { address: string },
  role: string,
  opts: SubmitOpts = {},
) {
  return submitTx(
    api.tx.StorageProvider.set_member({
      bucket_id: bucketId,
      member: member.address,
      role: Enum(role as never),
    }),
    admin.signer,
    { label: `set_member(${role})`, ...opts },
  );
}

export async function removeMember(
  api: ParachainApi,
  admin: ChainSigner,
  bucketId: bigint,
  member: ChainSigner | { address: string },
  opts: SubmitOpts = {},
) {
  return submitTx(
    api.tx.StorageProvider.remove_member({
      bucket_id: bucketId,
      member: member.address,
    }),
    admin.signer,
    { label: "remove_member", ...opts },
  );
}

/** A provider and the commit it signed. */
export type CheckpointSigner = {
  provider: ChainSigner | { address: string };
  commit: ProviderCommit;
};

/**
 * Builds a `checkpoint` tx. Throws before building it when a signer signed a
 * different commitment (`mmr_root`, `start_seq`, `leaf_count`) than the first
 * signer: the chain would reject the tx with `InvalidSignature` without naming
 * the provider. Also throws when a provider is listed twice: the chain counts a
 * repeated signer once, so the duplicate adds fee and no signature.
 */
export function checkpointTx(
  api: ParachainApi,
  bucketId: bigint,
  signers: CheckpointSigner[],
  consistencyProof?: ProviderConsistencyProof,
) {
  if (signers.length === 0) throw new Error("checkpointTx: at least one signer is required");
  const commitment = commitmentOf(signers[0].commit);
  signers.forEach(({ provider, commit }, i) => {
    const other = commitmentOf(commit);
    if (
      other.mmr_root.toLowerCase() !== commitment.mmr_root.toLowerCase() ||
      other.start_seq !== commitment.start_seq ||
      other.leaf_count !== commitment.leaf_count
    ) {
      throw new Error(
        `checkpointTx: ${provider.address} signed a different commitment than ` +
          signers[0].provider.address,
      );
    }
    if (signers.slice(0, i).some((s) => sameAddress(s.provider.address, provider.address))) {
      throw new Error(`checkpointTx: ${provider.address} is listed more than once`);
    }
  });
  return api.tx.StorageProvider.checkpoint({
    bucket_id: bucketId,
    commitment,
    consistency_proof: consistencyProof && {
      prev_peaks: consistencyProof.prev_peaks.map(asHex),
      items: consistencyProof.items.map(asHex),
    },
    signatures: signers.map(({ provider, commit }) => [
      provider.address,
      decodeMultiSignature(commit.provider_signature),
    ]),
  });
}

function commitmentOf({ mmr_root, start_seq, leaf_count }: ProviderCommit) {
  return { mmr_root: asHex(mmr_root), start_seq: BigInt(start_seq), leaf_count: BigInt(leaf_count) };
}

/**
 * Submits a `checkpoint` signed by `client`; see {@link checkpointTx}. Adds
 * the consistency proof the chain needs ({@link checkpointConsistencyProof}).
 */
export async function submitClientCheckpoint(
  api: ParachainApi,
  client: ChainSigner,
  bucketId: bigint,
  signers: CheckpointSigner[],
  opts: SubmitOpts = {},
) {
  const proof = await checkpointConsistencyProof(api, client, bucketId, signers);
  return submitTx(checkpointTx(api, bucketId, signers, proof), client.signer, {
    label: "checkpoint",
    ...opts,
  });
}

/**
 * The proof `checkpoint` needs for the commitment of `signers`: that the MMR
 * of the bucket's on-chain snapshot is a prefix of the commitment's MMR.
 * `undefined` unless the commitment appends to a snapshot with leaves. Takes
 * the proof from a signer's commit if one has it, and otherwise requests it
 * from the first signer's provider node with `client` (`GET
 * /checkpoint-signature` with the snapshot). Throws if that node's
 * commitment is not the signers' commitment.
 */
export async function checkpointConsistencyProof(
  api: ParachainApi,
  client: ChainSigner,
  bucketId: bigint,
  signers: CheckpointSigner[],
  readOpts: { at: "best" | "finalized" } = READ_OPTS,
): Promise<ProviderConsistencyProof | undefined> {
  if (signers.length === 0) return undefined;
  const snapshot = (await api.query.StorageProvider.Buckets.getValue(bucketId, readOpts))?.snapshot?.commitment;
  const commitment = commitmentOf(signers[0].commit);
  if (
    !snapshot ||
    snapshot.leaf_count === 0n ||
    commitment.start_seq !== snapshot.start_seq ||
    commitment.leaf_count <= snapshot.leaf_count
  ) {
    return undefined;
  }
  const prev = { mmrRoot: hexToBytes(asHex(snapshot.mmr_root)), startSeq: snapshot.start_seq, leafCount: snapshot.leaf_count };
  const next = { mmrRoot: hexToBytes(commitment.mmr_root), startSeq: commitment.start_seq, leafCount: commitment.leaf_count };
  const carried = signers
    .map(({ commit }) => commit.consistency_proof)
    .find((proof) => proof && verifyConsistencyProof(decodeConsistencyProof(proof), prev, next));
  if (carried) return carried;

  const { provider, commit } = signers[0];
  const info = await api.query.StorageProvider.Providers.getValue(provider.address, readOpts);
  const url = info && parseMultiaddrToUrl(new TextDecoder().decode(info.multiaddr));
  if (!url) throw new Error(`Provider ${provider.address} has no resolvable HTTP endpoint`);
  const fetched = await fetchCheckpointSignature(url, bucketId, commit.agreement_id, client, prev);
  const same = commitmentOf(fetched);
  if (
    same.mmr_root.toLowerCase() !== commitment.mmr_root.toLowerCase() ||
    same.start_seq !== commitment.start_seq ||
    same.leaf_count !== commitment.leaf_count
  ) {
    throw new Error(
      `Provider ${provider.address} has another commitment for bucket ${bucketId} ` +
        `(start_seq ${same.start_seq}, leaf_count ${same.leaf_count}) than the one to checkpoint`,
    );
  }
  if (!fetched.consistency_proof) {
    throw new Error(`Provider ${provider.address} returned no consistency proof for bucket ${bucketId}`);
  }
  return fetched.consistency_proof;
}

/**
 * Submits `challenge_offchain` on a commitment the provider signed in
 * `/commit`. The leaf must be past the end of the bucket's snapshot, or the
 * bucket must have no snapshot: the chain rejects a leaf that the snapshot
 * covers (`LeafInSnapshot`). Use {@link challengeCheckpoint} for that leaf.
 */
export async function challengeOffchain(
  api: ParachainApi,
  client: ChainSigner,
  provider: ChainSigner | { address: string },
  bucketId: bigint,
  upload: {
    /** The provider's agreement that `providerSignature` is under. */
    agreementId: number;
    mmrRoot: string;
    startSeq: bigint | number | string;
    leafCount: bigint | number | string;
    leafIndex: bigint | number | string;
    providerSignature: string;
    chunkIndex?: bigint;
  },
  opts: SubmitOpts = {},
) {
  // Finalized: the challenge_id must survive to the respond that references it
  // (a best-block reorg would invalidate it, and the chain would reject the
  // response as `Stale`).
  const result = await submitTxFinalized(
    api.tx.StorageProvider.challenge_offchain({
      bucket_id: bucketId,
      provider: provider.address,
      // `agreement_id` and `commitment` (mmr_root, start_seq, leaf_count)
      // are what the provider signed over in /commit; passed through
      // verbatim so the pallet's CommitmentPayload reconstruction matches
      // the signature.
      agreement_id: upload.agreementId,
      commitment: {
        mmr_root: asHex(upload.mmrRoot),
        start_seq: BigInt(upload.startSeq),
        leaf_count: BigInt(upload.leafCount),
      },
      // `target` is the leaf+chunk being challenged within that commitment.
      target: {
        leaf_index: BigInt(upload.leafIndex),
        chunk_index: upload.chunkIndex ?? 0n,
      },
      provider_signature: decodeMultiSignature(upload.providerSignature),
    }),
    client.signer,
    { label: "challenge_offchain", ...opts },
  );
  return requireOneEvent(
    result.events,
    api.event.StorageProvider.ChallengeCreated,
    "ChallengeCreated (offchain)",
  ).challenge_id;
}

export async function challengeCheckpoint(
  api: ParachainApi,
  client: ChainSigner,
  provider: ChainSigner | { address: string },
  bucketId: bigint,
  leafIndex: number | bigint,
  opts: SubmitOpts = {},
) {
  // Finalized: see challengeOffchain.
  const result = await submitTxFinalized(
    api.tx.StorageProvider.challenge_checkpoint({
      bucket_id: bucketId,
      provider: provider.address,
      target: {
        leaf_index: BigInt(leafIndex),
        chunk_index: 0n,
      },
    }),
    client.signer,
    { label: "challenge_checkpoint", ...opts },
  );
  return requireOneEvent(
    result.events,
    api.event.StorageProvider.ChallengeCreated,
    "ChallengeCreated (checkpoint)",
  ).challenge_id;
}

export async function cancelChallenge(
  api: ParachainApi,
  challenger: ChainSigner,
  challengeId: { deadline: number; index: number },
  opts: SubmitOpts = {},
) {
  return submitTx(
    api.tx.StorageProvider.cancel_challenge({ challenge_id: challengeId }),
    challenger.signer,
    { label: "cancel_challenge", ...opts },
  );
}

/**
 * Slash the provider of a challenge that expired without a response. Anyone
 * may call it; the challenger's deposit is refunded and the call is free on
 * success.
 */
export async function resolveExpiredChallenge(
  api: ParachainApi,
  signer: ChainSigner,
  challengeId: { deadline: number; index: number },
  opts: SubmitOpts = {},
) {
  return submitTx(
    api.tx.StorageProvider.resolve_expired_challenge({ challenge_id: challengeId }),
    signer.signer,
    { label: "resolve_expired_challenge", ...opts },
  );
}

export async function endAgreement(
  api: ParachainApi,
  client: ChainSigner,
  provider: ChainSigner | { address: string },
  bucketId: bigint,
  action: string = "Pay",
  actionValue?: unknown,
  opts: SubmitOpts = {},
) {
  return submitTx(
    api.tx.StorageProvider.end_agreement({
      bucket_id: bucketId,
      provider: provider.address,
      action:
        actionValue !== undefined
          ? Enum(action as never, actionValue as never)
          : Enum(action as never),
    }),
    client.signer,
    { label: `end_agreement(${action})`, ...opts },
  );
}

export async function addStake(
  api: ParachainApi,
  provider: ChainSigner,
  amount: bigint,
  opts: SubmitOpts = {},
) {
  return submitTx(
    api.tx.StorageProvider.add_stake({ amount }),
    provider.signer,
    { label: "add_stake", ...opts },
  );
}

export async function deregisterProvider(
  api: ParachainApi,
  provider: ChainSigner,
  opts: SubmitOpts = {},
) {
  return submitTx(
    api.tx.StorageProvider.deregister_provider(),
    provider.signer,
    { label: "deregister_provider", ...opts },
  );
}

export async function updateProviderMultiaddr(
  api: ParachainApi,
  provider: ChainSigner,
  multiaddr: string | Uint8Array,
  opts: SubmitOpts = {},
) {
  const bytes =
    typeof multiaddr === "string" ? new TextEncoder().encode(multiaddr) : multiaddr;
  return submitTx(
    api.tx.StorageProvider.update_provider_multiaddr({ multiaddr: bytes }),
    provider.signer,
    { label: "update_provider_multiaddr", ...opts },
  );
}

export async function setMinProviders(
  api: ParachainApi,
  admin: ChainSigner,
  bucketId: bigint,
  minProviders: number,
  opts: SubmitOpts = {},
) {
  return submitTx(
    api.tx.StorageProvider.set_min_providers({
      bucket_id: bucketId,
      min_providers: minProviders,
    }),
    admin.signer,
    { label: "set_min_providers", ...opts },
  );
}

/**
 * Collect the payment of an expired agreement that its owner did not settle.
 * Any account can call it, for a bucket that the `claimable_agreements`
 * runtime API lists: the owner's settlement window has passed. It pays the
 * provider in full, removes the agreement and releases its bytes from the
 * provider's `committed_bytes`.
 */
export async function claimExpiredAgreement(
  api: ParachainApi,
  caller: ChainSigner,
  provider: ChainSigner | { address: string },
  bucketId: bigint,
  opts: SubmitOpts = {},
) {
  return submitTx(
    // Any account can call; the runtime pays `provider`.
    api.tx.StorageProvider.claim_expired_agreement({
      bucket_id: bucketId,
      provider: provider.address,
    }),
    caller.signer,
    { label: "claim_expired_agreement", ...opts },
  );
}

export async function extendAgreement(
  api: ParachainApi,
  client: ChainSigner,
  bucketId: bigint,
  provider: ChainSigner | { address: string },
  params: any,
  opts: SubmitOpts = {},
) {
  return submitTx(
    api.tx.StorageProvider.extend_agreement({
      bucket_id: bucketId,
      provider: provider.address,
      ...params,
    }),
    client.signer,
    { label: "extend_agreement", ...opts },
  );
}

export async function topUpAgreement(
  api: ParachainApi,
  client: ChainSigner,
  bucketId: bigint,
  provider: ChainSigner | { address: string },
  params: any,
  opts: SubmitOpts = {},
) {
  return submitTx(
    api.tx.StorageProvider.top_up_agreement({
      bucket_id: bucketId,
      provider: provider.address,
      ...params,
    }),
    client.signer,
    { label: "top_up_agreement", ...opts },
  );
}

export async function transferAgreementOwnership(
  api: ParachainApi,
  client: ChainSigner,
  bucketId: bigint,
  provider: ChainSigner | { address: string },
  newOwner: ChainSigner | { address: string },
  opts: SubmitOpts = {},
) {
  return submitTx(
    api.tx.StorageProvider.transfer_agreement_ownership({
      bucket_id: bucketId,
      provider: provider.address,
      new_owner: newOwner.address,
    }),
    client.signer,
    { label: "transfer_agreement_ownership", ...opts },
  );
}

export async function setExtensionsBlocked(
  api: ParachainApi,
  provider: ChainSigner,
  bucketId: bigint,
  blocked: boolean,
  opts: SubmitOpts = {},
) {
  return submitTx(
    api.tx.StorageProvider.set_extensions_blocked({
      bucket_id: bucketId,
      blocked,
    }),
    provider.signer,
    { label: "set_extensions_blocked", ...opts },
  );
}

export async function freezeBucket(
  api: ParachainApi,
  client: ChainSigner,
  bucketId: bigint,
  opts: SubmitOpts = {},
) {
  const result = await submitTx(
    api.tx.StorageProvider.freeze_bucket({ bucket_id: bucketId }),
    client.signer,
    { label: "freeze_bucket", ...opts },
  );
  return requireOneEvent(
    result.events,
    api.event.StorageProvider.BucketFrozen,
    "BucketFrozen",
  );
}

/**
 * Delete a bucket that has no agreements (admin only). Open challenges do
 * not block the call. The caller must be the bucket's only member
 * (`BucketHasMembers` otherwise).
 * Releases the bucket's and the caller's member storage deposit to whoever
 * paid it.
 */
export async function deleteBucket(
  api: ParachainApi,
  admin: ChainSigner,
  bucketId: bigint,
  opts: SubmitOpts = {},
) {
  const result = await submitTx(
    api.tx.StorageProvider.delete_bucket({ bucket_id: bucketId }),
    admin.signer,
    { label: "delete_bucket", ...opts },
  );
  return requireOneEvent(
    result.events,
    api.event.StorageProvider.BucketDeleted,
    "BucketDeleted",
  );
}

/** Read a bucket's visibility; throws when the bucket does not exist. */
export async function getBucketVisibility(
  api: ParachainApi,
  bucketId: bigint,
): Promise<Visibility> {
  const bucket = await api.query.StorageProvider.Buckets.getValue(bucketId);
  if (!bucket) throw new Error(`Bucket ${bucketId} not found`);
  return bucket.visibility.type;
}

/**
 * Set bucket read visibility via `set_bucket_visibility` (admin only).
 * Flips `Public` ⇄ `Private` unconditionally in both directions; publicizing
 * cannot recall data already disclosed.
 */
export async function setBucketVisibility(
  api: ParachainApi,
  client: ChainSigner,
  bucketId: bigint,
  visibility: Visibility,
  opts: SubmitOpts = {},
) {
  const result = await submitTx(
    api.tx.StorageProvider.set_bucket_visibility({
      bucket_id: bucketId,
      visibility: Enum(visibility),
    }),
    client.signer,
    { label: "set_bucket_visibility", ...opts },
  );
  return requireOneEvent(
    result.events,
    api.event.StorageProvider.BucketVisibilityChanged,
    "BucketVisibilityChanged",
  );
}
