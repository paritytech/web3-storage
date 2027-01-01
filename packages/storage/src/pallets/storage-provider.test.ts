// SPDX-License-Identifier: Apache-2.0

import { describe, expect, it } from "vitest";

import type { ParachainApi } from "../address.js";
import type { ProviderCommit } from "../provider-http.js";
import { checkCommit } from "./storage-provider.js";

const PROVIDER = "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY";

/** Chain state for `checkCommit`: the provider's agreement, the anchor block and the bucket's snapshot. */
function chain(state: {
  agreement?: { agreement_id: number; expires_at: number };
  now: number;
  snapshot?: { start_seq: bigint; leaf_count: bigint };
}): ParachainApi {
  return {
    apis: { StorageProviderApi: { current_anchor_block: async () => state.now } },
    query: {
      StorageProvider: {
        StorageAgreements: { getValue: async () => state.agreement },
        Buckets: { getValue: async () => ({ snapshot: state.snapshot && { commitment: state.snapshot } }) },
      },
    },
  } as unknown as ParachainApi;
}

function commit(startSeq: number, leafCount: number): ProviderCommit {
  return { agreement_id: 7, mmr_root: "0x", start_seq: startSeq, leaf_count: leafCount, provider_signature: "0x" };
}

describe("checkCommit", () => {
  const agreement = { agreement_id: 7, expires_at: 100 };

  it("accepts a commitment under an unexpired agreement that contains the snapshot", async () => {
    await checkCommit(chain({ agreement, now: 99 }), 1n, PROVIDER, commit(0, 0));
    const snapshot = { start_seq: 5n, leaf_count: 10n };
    await checkCommit(chain({ agreement, now: 99, snapshot }), 1n, PROVIDER, commit(5, 10));
    await checkCommit(chain({ agreement, now: 99, snapshot }), 1n, PROVIDER, commit(5, 11));
  });

  it("rejects a commitment under an expired, replaced or missing agreement", async () => {
    const check = (state: Parameters<typeof chain>[0]) => checkCommit(chain(state), 1n, PROVIDER, commit(0, 1));
    await expect(check({ agreement, now: 100 })).rejects.toThrow(/expired at anchor block 100/);
    await expect(check({ agreement: { agreement_id: 8, expires_at: 100 }, now: 99 })).rejects.toThrow(/no agreement 7/);
    await expect(check({ now: 99 })).rejects.toThrow(/no agreement 7/);
  });

  it("rejects a commitment that does not contain the on-chain snapshot", async () => {
    const snapshot = { start_seq: 5n, leaf_count: 10n };
    const check = (c: ProviderCommit, s?: typeof snapshot) => checkCommit(chain({ agreement, now: 0, snapshot: s }), 1n, PROVIDER, c);
    await expect(check(commit(5, 9), snapshot)).rejects.toThrow(/does not contain the on-chain snapshot/);
    await expect(check(commit(4, 11), snapshot)).rejects.toThrow(/does not contain the on-chain snapshot/);
    await expect(check(commit(1, 3))).rejects.toThrow(/does not contain the on-chain snapshot/);
  });
});
