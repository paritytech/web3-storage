// SPDX-License-Identifier: GPL-3.0-only

import { describe, it, expect } from 'vitest'
import { isAgreementActive } from './agreementActive'

describe('isAgreementActive', () => {
  const active = { status: 'active' as const, endBlock: 100 }

  it('is active up to and including the end block', () => {
    expect(isAgreementActive(active, 99)).toBe(true)
    expect(isAgreementActive(active, 100)).toBe(true)
  })

  it('is not active after the end block, even with a load-time status of active', () => {
    expect(isAgreementActive(active, 101)).toBe(false)
  })

  it('keeps the load-time status while the anchor block is not loaded', () => {
    expect(isAgreementActive(active, 0)).toBe(true)
  })

  it('is not active for an expired or terminated status', () => {
    expect(isAgreementActive({ status: 'expired', endBlock: 100 }, 50)).toBe(false)
    expect(isAgreementActive({ status: 'terminated', endBlock: 100 }, 50)).toBe(false)
  })
})
