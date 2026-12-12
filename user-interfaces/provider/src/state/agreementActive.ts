// SPDX-License-Identifier: GPL-3.0-only

/**
 * Whether an agreement is active at `anchorBlock`. `status` is computed when
 * the agreements load, so an agreement that expires later still has
 * `'active'`; the comparison with the current anchor block corrects that.
 * An anchor block of 0 means "not loaded" and changes nothing.
 */
export function isAgreementActive(
  agreement: { status: 'active' | 'expired' | 'terminated'; endBlock: number },
  anchorBlock: number,
): boolean {
  return agreement.status === 'active' && anchorBlock <= agreement.endBlock
}
