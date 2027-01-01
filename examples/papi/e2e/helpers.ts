// SPDX-License-Identifier: Apache-2.0

/**
 * E2E test utilities for the web3-storage test suite.
 *
 * Provides `runTest`, `runSuite`, and `submitTxExpectFailure` so each
 * workflow file can focus on scenario logic.
 */

import assert from "node:assert";
import type { PolkadotClient } from "polkadot-api";
import type { TxCreator } from "polkadot-api/tx-creator";
import {
  bytesEq,
  connect,
  createBucketWithPrimary,
  formatDispatchError,
  getAgreementNonce,
  getProviderAgreement,
  hashChildren,
  negotiateTerms,
  putInternalNode,
  READ_OPTS,
  waitForBlockProduction,
  waitForChainReady,
  waitForNextBlock,
  type ChainConnection,
  type ChainSigner,
  type ParachainApi,
  type ProviderAgreement,
  type SignedTerms,
  type FsTree,
  type SubmittableTx,
  Web3Storage,
  type NegotiateRequest,
} from "@web3-storage/sdk";

// ── Test runner primitives ──────────────────────────────────────────────────

/**
 * Run a single test function and print PASS/FAIL.
 * Returns `{ name, passed, error? }`.
 */
export interface TestResult {
  name: string;
  passed: boolean;
  error?: Error;
}

export async function runTest(name: string, fn: () => Promise<void>): Promise<TestResult> {
  const t0 = Date.now();
  try {
    await fn();
    const ms = Date.now() - t0;
    console.log(`  ✅ PASS  ${name}  (${ms}ms)`);
    return { name, passed: true };
  } catch (err) {
    const ms = Date.now() - t0;
    console.log(`  ❌ FAIL  ${name}  (${ms}ms)`);
    console.log(`          ${(err as Error).message || err}`);
    if ((err as Error).stack) {
      const firstFrame = (err as Error).stack!.split("\n").find((l) => l.includes("file://"));
      if (firstFrame) console.log(`         ${firstFrame.trim()}`);
    }
    return { name, passed: false, error: err as Error };
  }
}

/**
 * Run an ordered array of `{ name, fn }` tests, print a summary table,
 * and set `process.exitCode = 1` if any test failed.
 *
 * @param {string} suiteName  — banner label
 * @param {Array<{name: string, fn: Function}>} tests
 * @param {object} ctx  — shared context passed to each `fn(ctx)`
 */
export async function runSuite<C>(
  suiteName: string,
  tests: Array<{ name: string; fn: (ctx: C) => Promise<void> }>,
  ctx: C,
): Promise<{ passed: number; failed: number; total: number }> {
  console.log(`\n${"=".repeat(70)}`);
  console.log(`  ${suiteName}`);
  console.log(`${"=".repeat(70)}\n`);

  const results = [];
  for (const { name, fn } of tests) {
    const result = await runTest(name, () => fn(ctx));
    results.push(result);
  }

  // ── Summary ──
  const passed = results.filter((r) => r.passed).length;
  const failed = results.filter((r) => !r.passed).length;
  console.log(`\n${"─".repeat(70)}`);
  console.log(
    `  ${suiteName}: ${passed} passed, ${failed} failed, ${results.length} total`
  );
  console.log(`${"─".repeat(70)}\n`);

  if (failed > 0) {
    console.log("  Failed tests:");
    for (const r of results.filter((r) => !r.passed)) {
      console.log(`    - ${r.name}: ${r.error?.message || "unknown"}`);
    }
    process.exitCode = 1;
  }
  return { passed, failed, total: results.length };
}

// ── Failure assertion ───────────────────────────────────────────────────────

/**
 * Submit a transaction and assert it is *included* but *dispatches with an
 * error* whose stringified representation contains `expectedError`.
 *
 * The included-block result (`inBestBlock`) is the source of truth: a
 * dispatch failure surfaces as `result.ok === false` with a typed
 * `result.dispatchError`, which we match via {@link formatDispatchError}. The
 * "tx succeeded" and "wrong error" assertions are checked on that typed result
 * and are NOT message-matched against `expectedError` — an earlier version
 * caught its own assertion errors and, because those messages embed
 * `expectedError`, silently reported a wrongly-succeeding tx as a pass.
 *
 * Only a pre-inclusion throw (PAPI rejecting the tx as invalid before it lands,
 * or the timeout) reaches the catch. Some runtime rejections do surface that
 * way, so we accept it only when the thrown message names `expectedError`;
 * anything else is a genuine infrastructure failure and is re-thrown.
 */
export async function submitTxExpectFailure(
  tx: SubmittableTx,
  signer: TxCreator,
  expectedError: string,
  label: string,
) {
  let result: any;
  try {
    const observable = tx.createSubmitAndWatch(signer);
    result = await new Promise<any>((resolve, reject) => {
      let done = false;
      let sub: { unsubscribe(): void } | undefined;
      const cleanup = () => {
        done = true;
        clearTimeout(timer);
        if (sub) sub.unsubscribe();
      };
      const timer = setTimeout(() => {
        if (!done) {
          cleanup();
          reject(new Error(`${label}: timed out after 180s`));
        }
      }, 180_000);
      sub = observable.subscribe({
        next: (ev) => {
          if (done) return;
          if (ev.type === "inBestBlock") {
            cleanup();
            resolve(ev);
          }
        },
        error: (err) => {
          if (done) return;
          cleanup();
          reject(err);
        },
      });
    });
  } catch (err) {
    // Pre-inclusion throw (invalid tx) or timeout. Accept only if it clearly
    // names the expected dispatch error; otherwise it is an infra failure.
    if ((err as Error).message?.includes(expectedError)) return;
    throw err;
  }

  // Included. Assert it dispatched with the expected error — on the typed
  // result, never by message-matching (which would mask a succeeding tx).
  if (result.ok) {
    throw new Error(
      `${label}: expected dispatch failure containing "${expectedError}", but tx succeeded`
    );
  }
  const errStr = formatDispatchError(result.dispatchError);
  if (!errStr.includes(expectedError)) {
    throw new Error(
      `${label}: expected error containing "${expectedError}", got "${errStr}"`
    );
  }
  return result;
}

// ── Shared setup helper ─────────────────────────────────────────────────────

/**
 * Standard preamble for every E2E workflow: connect, wait for chain, return
 * `{ papi, api }`.
 */
export async function setupChain(chainWs: string): Promise<ChainConnection> {
  const { papi, api } = connect(chainWs);
  await waitForChainReady(api);
  await waitForBlockProduction(api);
  await waitForNextBlock(papi);
  return { papi, api };
}

/**
 * Grab the free balance for an account.
 */
export async function getFree(api: ParachainApi, who: ChainSigner): Promise<bigint> {
  const acc = await api.query.System.Account.getValue(who.address, READ_OPTS);
  return acc.data.free;
}

// ── Off-chain agreement helpers (negotiate -> establish, #105) ───────────────

export interface NegotiateOpts {
  maxBytes: bigint;
  duration: number;
  /** Set for a quote against an existing bucket. */
  bucketId?: bigint | null;
  replicaParams?: NegotiateRequest["replica_params"];
  /** Defaults to the provider's current on-chain price_per_byte. */
  pricePerByte?: bigint | null;
}

/**
 * Negotiate provider-signed terms for `owner` against `provider`'s /negotiate
 * endpoint, defaulting price_per_byte to the provider's on-chain setting.
 */
export async function negotiateSigned(
  api: ParachainApi,
  providerUrl: string,
  owner: ChainSigner,
  provider: ChainSigner,
  { maxBytes, duration, bucketId = null, replicaParams = null, pricePerByte = null }: NegotiateOpts,
): Promise<SignedTerms> {
  const [nonce, price] = await Promise.all([
    getAgreementNonce(api, owner.address),
    pricePerByte ??
      api.query.StorageProvider.Providers.getValue(provider.address, READ_OPTS).then(
        (info) => info?.settings?.price_per_byte ?? 1n,
      ),
  ]);
  return negotiateTerms(providerUrl, {
    owner: owner.address,
    max_bytes: maxBytes,
    duration,
    price_per_byte: price,
    nonce,
    bucket: bucketId,
    replica_params: replicaParams,
  });
}

/**
 * Negotiate signed terms and redeem them via create_bucket_with_primary.
 * Returns the new bucket id, the signed terms (handy for replica flows) and
 * the provider's agreement on the bucket, which commits and commitment reads
 * take.
 */
export async function negotiateAndEstablish(
  api: ParachainApi,
  providerUrl: string,
  owner: ChainSigner,
  provider: ChainSigner,
  opts: NegotiateOpts,
  // Finalize the establish when an immediate provider upload follows: the
  // provider reads bucket membership from finalized state, so an in-block
  // establish would race it (see tx.ts — "finalized" for cross-referenced effects).
  finalized = false,
): Promise<{ bucketId: bigint; signed: SignedTerms; agreement: ProviderAgreement }> {
  const signed = await negotiateSigned(api, providerUrl, owner, provider, opts);
  const { bucketId } = await createBucketWithPrimary(
    api,
    owner,
    provider,
    signed,
    finalized ? { mode: "finalized" } : {},
  );
  const agreement = await getProviderAgreement(api, bucketId, provider.address);
  return { bucketId, signed, agreement };
}

/** Upload the internal node over `left` and `right`, check its hash and return it. */
export async function putInternal(
  providerUrl: string,
  bucketId: bigint,
  signer: ChainSigner,
  left: Uint8Array,
  right: Uint8Array,
): Promise<Uint8Array> {
  const { cid } = await putInternalNode(providerUrl, bucketId, left, right, signer);
  assert.ok(bytesEq(cid, hashChildren(left, right)), "internal node hash must equal H(left, right)");
  return cid;
}

// ── Bucket access after a membership change ──────────────────────────────────

/** Bound on how long the provider may take to apply a membership change. */
const MEMBERSHIP_DEADLINE_MS = 60_000;

export const INSUFFICIENT_ROLE = /: 403 \{"error":"insufficient_role"\}/;

/**
 * `Web3Storage` for `signer` against the provider at `providerUrl`. Chain
 * writes wait for finalization: the provider reads bucket membership from its
 * finalized view, so an in-block change would race the next HTTP request.
 */
export function storageFor(client: PolkadotClient, signer: ChainSigner, providerUrl: string): Web3Storage {
  return new Web3Storage({
    client,
    signer,
    providerUrl,
    readOpts: READ_OPTS,
    submitMode: "finalized",
  });
}

/** The file at `path` in `tree`, decoded as UTF-8. */
export async function readText(tree: FsTree, path: string): Promise<string> {
  return new TextDecoder().decode((await tree.getFile(path)).bytes);
}

/** Retry `fn` until it resolves; fail with the last error after the deadline. */
export async function eventually<T>(fn: () => Promise<T>, label: string): Promise<T> {
  const started = Date.now();
  let last: unknown;
  while (Date.now() - started < MEMBERSHIP_DEADLINE_MS) {
    try {
      return await fn();
    } catch (err) {
      last = err;
    }
    await new Promise((resolve) => setTimeout(resolve, 500));
  }
  assert.fail(`${label}: not satisfied within ${MEMBERSHIP_DEADLINE_MS}ms: ${last}`);
}

/**
 * Retry until `fn` rejects with an error matching `expected`; rethrow any
 * other error at once; fail if it keeps resolving past the deadline.
 */
export async function eventuallyRejects(
  fn: () => Promise<unknown>,
  expected: RegExp,
  label: string
): Promise<void> {
  const started = Date.now();
  while (Date.now() - started < MEMBERSHIP_DEADLINE_MS) {
    try {
      await fn();
    } catch (err) {
      if (expected.test((err as Error).message)) return;
      throw err;
    }
    await new Promise((resolve) => setTimeout(resolve, 500));
  }
  assert.fail(`${label}: still accepted after ${MEMBERSHIP_DEADLINE_MS}ms`);
}
