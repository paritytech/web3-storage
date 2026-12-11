// SPDX-License-Identifier: Apache-2.0

import { describe, expect, it } from "vitest";
import { isAgreementClaimable } from "./storage-provider.js";

describe("isAgreementClaimable", () => {
  const expiresAt = 500;
  const settlementTimeout = 50;

  // The pallet rejects the claim at `expires_at + SettlementTimeout` and
  // accepts it one block later; a claim sent a block early pays a fee for
  // nothing.
  it("is false up to the last block of the owner's settlement window", () => {
    expect(isAgreementClaimable(expiresAt, 499, settlementTimeout)).toBe(false);
    expect(isAgreementClaimable(expiresAt, 501, settlementTimeout)).toBe(false);
    expect(isAgreementClaimable(expiresAt, 550, settlementTimeout)).toBe(false);
  });

  it("is true from the first block after the settlement window", () => {
    expect(isAgreementClaimable(expiresAt, 551, settlementTimeout)).toBe(true);
  });
});
