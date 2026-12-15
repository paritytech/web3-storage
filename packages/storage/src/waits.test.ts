// SPDX-License-Identifier: Apache-2.0

import { Subject } from "rxjs";
import { describe, expect, it, vi } from "vitest";
import type { ParachainApi } from "./address.js";
import { firstMatch, waitForChallengeDefended } from "./waits.js";

describe("firstMatch", () => {
  it("skips non-matching emissions and resolves with the first match", async () => {
    const source = new Subject<number>();
    const p = firstMatch(source, (n) => n > 2, { timeoutMs: 1_000 });
    source.next(1);
    source.next(2);
    source.next(3);
    await expect(p).resolves.toBe(3);
  });

  it("times out with the description in the error", async () => {
    const source = new Subject<number>();
    await expect(
      firstMatch(source, () => false, { timeoutMs: 20, description: "the thing" }),
    ).rejects.toThrow("Timed out after 20ms waiting for the thing");
  });

  it("drives onTick while waiting", async () => {
    vi.useFakeTimers();
    const source = new Subject<number>();
    const ticks: number[] = [];
    const p = firstMatch(source, (n) => n === 1, {
      timeoutMs: 5_000,
      tickMs: 100,
      onTick: (ms) => ticks.push(ms),
    });
    await vi.advanceTimersByTimeAsync(350);
    source.next(1);
    await p;
    vi.useRealTimers();
    expect(ticks.length).toBe(3);
  });
});

describe("waitForChallengeDefended", () => {
  type Defended = {
    challenge_id: { deadline: number; index: number };
    provider_cost: bigint;
  };

  function apiWith(blocks: Subject<{ events: Array<{ payload: Defended }> }>) {
    return {
      event: { StorageProvider: { ChallengeDefended: { watch: () => blocks } } },
    } as unknown as ParachainApi;
  }

  it("resolves with the event of the given challenge only", async () => {
    const blocks = new Subject<{ events: Array<{ payload: Defended }> }>();
    const p = waitForChallengeDefended(apiWith(blocks), { deadline: 10, index: 1 });
    blocks.next({ events: [{ payload: { challenge_id: { deadline: 10, index: 0 }, provider_cost: 1n } }] });
    blocks.next({
      events: [
        { payload: { challenge_id: { deadline: 11, index: 1 }, provider_cost: 2n } },
        { payload: { challenge_id: { deadline: 10, index: 1 }, provider_cost: 3n } },
      ],
    });
    await expect(p).resolves.toMatchObject({ provider_cost: 3n });
  });

  it("times out naming the challenge", async () => {
    const blocks = new Subject<{ events: Array<{ payload: Defended }> }>();
    await expect(
      waitForChallengeDefended(apiWith(blocks), { deadline: 10, index: 1 }, { timeoutMs: 20 }),
    ).rejects.toThrow("Timed out after 20ms waiting for ChallengeDefended for challenge 10/1");
  });
});
