// SPDX-License-Identifier: Apache-2.0

/**
 * E2E Workflow 12 — Provider HTTP Auth
 *
 * Accounts: //Dave (bucket admin), //Eve (writer), //Ferdie (reader),
 * //Charlie (never a member), //Alice (provider)
 *
 * Tests the provider node's signed-request guard end to end: the role ladder
 * as enforced over HTTP, rejection of unsigned/tampered/expired signatures,
 * that granting or revoking a role on chain is honoured by the provider, that
 * a new primary agreement is honoured, and that a signed walk of the bucket-id
 * space is refused without disturbing a real member.
 * What this workflow adds over the Rust tests is the wiring — real client-built
 * signatures, real status codes, real chain events — not the cache mechanics,
 * which are covered deterministically in crates/providers/auth and
 * provider-node/tests/coordinators/membership.rs.
 *
 * Workflow 06 covers the same ACL on-chain; this one is the off-chain half —
 * it is the only workflow that sends an `Authorization` header.
 *
 * The role ladder probes `PUT /node` (Writer) and `POST /delete` (Admin). Bucket-bound reads need `Reader` on a private
 * bucket: 12.13 covers that gate, 12.14 the hash-keyed reads that stay open.
 *
 * Usage: node e2e/12-provider-http-auth.js [chain_ws] [provider_url]
 */

import assert from "node:assert";
import {
  addPrimaryProvider,
  bytesToBase64,
  createBucket,
  ensureProviderRegistered,
  makeSigner,
  putChunk,
  removeMember,
  setMember,
  signProviderRequest,
  type ChainSigner,
} from "@web3-storage/sdk";
import { negotiateAndEstablish, negotiateSigned, runSuite, setupChain } from "./helpers.js";

const CHAIN_WS = process.argv[2] || "ws://127.0.0.1:2222";
const PROVIDER_URL = process.argv[3] || "http://127.0.0.1:3333";

/**
 * How long a membership change may take to reach the provider: normally the
 * event feed, a block or two after finality, with the membership cache's TTL
 * (`--auth-cache-ttl`, 30s by default) as the backstop - so allow for either.
 * Which one did the work is not asserted: over HTTP they separate only by
 * timing, so the assertion would turn on the chain's finality speed rather than
 * on the code. `membership_event_forces_the_next_lookup_to_re_resolve` in
 * provider-node/tests/coordinators/membership.rs pins it deterministically
 * instead - a 300s TTL, so only an event explains the re-resolve.
 */
const CHANGE_DEADLINE_MS = 40_000;

/**
 * How many distinct bucket ids 12.12 walks. Every one is a cache miss costing
 * the provider a chain storage query, so this stays small: CI runs the provider
 * with `--auth-cache-max-entries 64` so 200 ids cross the ceiling and exercise
 * eviction, where chasing the 10,000 default would take ~12,000 round trips and
 * blow the runner's 10-minute budget.
 */
const SCAN_IDS = 200;

/**
 * Per-request ceiling. Every probe here is a single provider call that normally
 * answers in milliseconds, so a request still open after this is hung - and
 * without a bound a hung request stalls the whole workflow until the runner
 * kills it at 10 minutes, reporting nothing about where it stopped.
 */
const REQUEST_TIMEOUT_MS = 30_000;

/** Send one request and return just the status; the body is drained and dropped. */
async function statusOf(method: string, path: string, init: RequestInit = {}): Promise<number> {
  const res = await fetch(new URL(path, PROVIDER_URL), {
    method,
    ...init,
    signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
  });
  await res.text();
  return res.status;
}

interface SignedProbe {
  /** Verb to sign, when it must differ from the one sent (tamper case). */
  signMethod?: string;
  /** Bucket to sign for, when it must differ from the one addressed (tamper case). */
  signBucket?: bigint;
  /** Signing time in ms since the epoch; defaults to now (stale-signature case). */
  time?: number;
  /** JSON body; sent with `Content-Type: application/json`. */
  body?: string;
}

/**
 * Status of a request signed by `who` and addressed at `bucketId`. The signed
 * verb and bucket default to the ones actually sent, so overriding either is
 * how the tamper cases below prove the signature is bound to both.
 */
async function signedStatus(
  who: ChainSigner,
  method: string,
  path: string,
  bucketId: bigint,
  { signMethod = method, signBucket = bucketId, time, body }: SignedProbe = {},
): Promise<number> {
  const headers: Record<string, string> = await signProviderRequest(
    who.signer,
    signMethod,
    signBucket,
    time,
  );
  if (body) headers["Content-Type"] = "application/json";
  return statusOf(method, path, { headers, body });
}

/**
 * Body for the Writer-guarded `PUT /node`. It has to be well-formed: axum
 * parses the JSON before the role check runs, so a junk body would 400 without
 * ever reaching the guard under test.
 */
function nodeBody(bucketId: bigint, text: string): string {
  const bytes = new TextEncoder().encode(text);
  return JSON.stringify({
    bucket_id: Number(bucketId),
    data: bytesToBase64(bytes),
    children: null,
  });
}

/** Status of a signed `PUT /node` storing `text` in `bucketId`. */
const writeStatus = (who: ChainSigner, bucketId: bigint, text: string) =>
  signedStatus(who, "PUT", "/node", bucketId, { body: nodeBody(bucketId, text) });

/**
 * Body for the Admin-guarded `POST /delete` (prune). Only ever sent by a
 * non-admin here: a prune that got past the guard would rewrite the bucket's
 * MMR, so the authorized path stays with the storage tests.
 */
const pruneBody = (bucketId: bigint, agreementId: number) =>
  JSON.stringify({ bucket_id: Number(bucketId), agreement_id: agreementId, new_start_seq: 0 });

/** Poll `probe` until it returns `want`; fail if the deadline passes first. */
async function waitForStatus(
  want: number,
  probe: () => Promise<number>,
  deadlineMs = CHANGE_DEADLINE_MS,
): Promise<number> {
  const started = Date.now();
  let last: number | null = null;
  while (Date.now() - started < deadlineMs) {
    last = await probe();
    if (last === want) return Date.now() - started;
    await new Promise((resolve) => setTimeout(resolve, 500));
  }
  assert.fail(`expected status ${want} within ${deadlineMs}ms, last saw ${last}`);
}

/** Assert the provider honours an on-chain membership change, and say how fast. */
async function assertChangeHonoured(want: number, probe: () => Promise<number>): Promise<void> {
  const elapsed = await waitForStatus(want, probe);
  console.log(`          ${want} ${elapsed}ms after the change`);
}

async function main() {
  const provider = makeSigner("//Alice");
  const admin = makeSigner("//Dave");
  const writer = makeSigner("//Eve");
  const reader = makeSigner("//Ferdie");
  const stranger = makeSigner("//Charlie");

  const { papi, api } = await setupChain(CHAIN_WS);
  await ensureProviderRegistered(api, provider, PROVIDER_URL);

  let bucketId: bigint;
  /** Id of the provider's agreement on the bucket. */
  let agreementId: number;

  const tests: Array<{ name: string; fn: () => Promise<void> }> = [];

  // ── Setup ─────────────────────────────────────────────────────────────────

  tests.push({
    name: "12.0 Bucket with one member per role",
    fn: async () => {
      // Finalized throughout: every assertion below is an HTTP request the
      // provider authorizes from chain state, so each membership change has to
      // be visible to it before the next probe rather than a block later.
      ({
        bucketId,
        agreement: { agreementId },
      } = await negotiateAndEstablish(
        api,
        PROVIDER_URL,
        admin,
        provider,
        { maxBytes: 1_048_576n, duration: 100 },
        true,
      ));
      await setMember(api, admin, bucketId, writer, "Writer", { mode: "finalized" });
      await setMember(api, admin, bucketId, reader, "Reader", { mode: "finalized" });
    },
  });

  // ── Role ladder over HTTP ─────────────────────────────────────────────────

  tests.push({
    name: "12.1 Admin writes",
    fn: async () => {
      assert.strictEqual(await writeStatus(admin, bucketId, "hello from the admin"), 200);
    },
  });

  tests.push({
    name: "12.2 Writer writes",
    fn: async () => {
      // Through the SDK rather than a raw probe: the happy path is worth
      // exercising exactly as a client drives it, header building included.
      const { hash } = await putChunk(PROVIDER_URL, bucketId, "hello from workflow 12", writer);
      assert.ok(hash.startsWith("0x"), "writer's upload should be accepted");
    },
  });

  tests.push({
    name: "12.3 Reader may not write",
    fn: async () => {
      const status = await writeStatus(reader, bucketId, "reader should not be able to store this");
      assert.strictEqual(status, 403, "a Reader must not satisfy a Writer endpoint");
    },
  });

  tests.push({
    name: "12.4 Writer may not prune",
    fn: async () => {
      const status = await signedStatus(writer, "POST", "/delete", bucketId, {
        body: pruneBody(bucketId, agreementId),
      });
      assert.strictEqual(status, 403, "a Writer must not satisfy an Admin endpoint");
    },
  });

  tests.push({
    name: "12.5 Non-member is refused",
    fn: async () => {
      const status = await writeStatus(stranger, bucketId, "non-member write");
      assert.strictEqual(status, 403, "a validly signed non-member must still be refused");
    },
  });

  // ── Signature and timestamp checks ────────────────────────────────────────

  tests.push({
    name: "12.6 Unsigned request is rejected",
    fn: async () => {
      const status = await statusOf("PUT", "/node", {
        headers: { "Content-Type": "application/json" },
        body: nodeBody(bucketId, "unsigned write"),
      });
      assert.strictEqual(status, 401);
    },
  });

  tests.push({
    name: "12.7 Timestamp outside max_skew is rejected",
    fn: async () => {
      // An hour old, against the 300s `--auth-max-skew` default: a captured
      // header must not stay replayable indefinitely.
      const anHourAgo = Date.now() - 3_600_000;
      const status = await signedStatus(writer, "PUT", "/node", bucketId, {
        time: anHourAgo,
        body: nodeBody(bucketId, "stale signature"),
      });
      assert.strictEqual(status, 401);
    },
  });

  tests.push({
    name: "12.8 Signature is bound to the HTTP method",
    fn: async () => {
      // Eve holds Writer, so only the method mismatch can fail this: the
      // provider rebuilds the message from the verb it actually received.
      const status = await signedStatus(writer, "PUT", "/node", bucketId, {
        signMethod: "GET",
        body: nodeBody(bucketId, "signed as a read, sent as a write"),
      });
      assert.strictEqual(status, 401, "a GET signature must not authorize a PUT");
    },
  });

  tests.push({
    name: "12.9 Signature is bound to the bucket",
    fn: async () => {
      const status = await signedStatus(writer, "PUT", "/node", bucketId, {
        signBucket: bucketId + 1n,
        body: nodeBody(bucketId, "signed for a different bucket"),
      });
      assert.strictEqual(status, 401, "a signature for another bucket must not authorize this one");
    },
  });

  // ── Cache invalidation from chain events ──────────────────────────────────

  tests.push({
    name: "12.10 Removal is honoured",
    fn: async () => {
      // Establish the starting point: the writer is authorized *and* cached, so
      // the 403 below has to come from the removal rather than from a cold
      // cache that never held them.
      assert.strictEqual(
        await writeStatus(writer, bucketId, "before removal"),
        200,
        "writer should still be authorized before the removal",
      );

      await removeMember(api, admin, bucketId, writer, { mode: "finalized" });

      await assertChangeHonoured(403, () => writeStatus(writer, bucketId, "after removal"));
    },
  });

  tests.push({
    name: "12.11 Re-adding is honoured",
    fn: async () => {
      // The granting direction: a member added back must not have to wait out a
      // cached set that excludes them.
      assert.strictEqual(
        await writeStatus(writer, bucketId, "before re-adding"),
        403,
        "writer should still be refused before being re-added",
      );

      await setMember(api, admin, bucketId, writer, "Writer", { mode: "finalized" });

      await assertChangeHonoured(200, () => writeStatus(writer, bucketId, "after re-adding"));
    },
  });

  // ── Bucket-id scan against the membership cache ───────────────────────────

  tests.push({
    name: "12.12 A signed bucket-id scan is refused and leaves a member authorized",
    fn: async () => {
      // Any keypair can walk the id space: auth runs before any
      // bucket-existence check and `PUT /node` is not rate limited, so each
      // distinct id caches one membership entry. What this pins is the
      // wiring - every unknown bucket is refused, and a burst of them costs a
      // real member nothing. How many entries stay resident is asserted in
      // crates/providers/auth/src/membership.rs, which can size the cap; the
      // provider reports no cache size, so it cannot be checked here.
      const base = bucketId + 1_000_000n; // clear of every id this suite creates
      const started = Date.now();
      for (let i = 0n; i < BigInt(SCAN_IDS); i++) {
        const scanned = base + i;
        const status = await writeStatus(stranger, scanned, "bucket-id scan");
        assert.strictEqual(status, 403, `scanned bucket ${scanned} should be refused`);
      }
      console.log(`          ${SCAN_IDS} ids scanned in ${Date.now() - started}ms`);

      // Whether Eve's entry survived the burst or was dropped and refetched
      // is invisible here, and that is fine: either way she stays authorized.
      assert.strictEqual(
        await writeStatus(writer, bucketId, "after the scan"),
        200,
        "a member must still be authorized after a bucket-id scan",
      );

      // Refusing every id is no good if the node dies holding them all.
      assert.strictEqual(await statusOf("GET", "/health"), 200, "provider should still be healthy");
    },
  });

  // ── Read gates ────────────────────────────────────────────────────────────

  tests.push({
    name: "12.13 Bucket-bound reads are Reader-gated",
    fn: async () => {
      const commitment = `/commitment?bucket_id=${bucketId}&agreement_id=${agreementId}`;
      // Unsigned: refused on the (private) bucket.
      assert.strictEqual(await statusOf("GET", commitment), 401);
      assert.strictEqual(await statusOf("GET", `/mmr_peaks?bucket_id=${bucketId}`), 401);
      // Signed by a non-member: refused.
      assert.strictEqual(
        await signedStatus(stranger, "GET", commitment, bucketId),
        403,
      );
      // A Reader member passes the same gates.
      assert.strictEqual(
        await signedStatus(reader, "GET", commitment, bucketId),
        200,
      );
      assert.strictEqual(
        await signedStatus(reader, "GET", `/mmr_peaks?bucket_id=${bucketId}`, bucketId),
        200,
      );
    },
  });

  tests.push({
    name: "12.14 Hash-keyed reads stay open (capability reads)",
    fn: async () => {
      // A chunk a Writer stored is fetchable by hash with no signature:
      // possession of the hash is the capability; the enumeration surfaces
      // that would reveal it are gated (12.13).
      const { hash } = await putChunk(PROVIDER_URL, bucketId, "capability read probe", writer);
      assert.strictEqual(await statusOf("GET", `/node?bucket_id=${bucketId}&hash=${hash}`), 200);
    },
  });

  // ── Cache invalidation from agreement events ──────────────────────────────

  tests.push({
    name: "12.15 A new primary agreement is honoured",
    fn: async () => {
      // The provider caches its own agreement on a bucket together with the
      // bucket's members, so a bucket it has no agreement on is refused and
      // that refusal is cached. Establishing the agreement must reach the
      // provider the same way a membership change does.
      const { bucketId: fresh } = await createBucket(api, admin, { mode: "finalized" });
      assert.strictEqual(
        await writeStatus(admin, fresh, "before the agreement"),
        403,
        "a bucket the provider has no agreement on must be refused",
      );

      const signed = await negotiateSigned(api, PROVIDER_URL, admin, provider, {
        maxBytes: 1_048_576n,
        duration: 100,
        bucketId: fresh,
      });
      await addPrimaryProvider(api, admin, provider, signed, { mode: "finalized" });

      await assertChangeHonoured(200, () => writeStatus(admin, fresh, "after the agreement"));
    },
  });

  await runSuite("12 — Provider HTTP Auth", tests, { api, papi });
  papi.destroy();
}

main()
  .catch((err) => {
    console.error(err);
    process.exitCode = 1;
  })
  .finally(() => {
    process.exit(process.exitCode || 0);
  });
