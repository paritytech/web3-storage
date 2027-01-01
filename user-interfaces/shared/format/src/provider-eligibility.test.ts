// SPDX-License-Identifier: GPL-3.0-only

import { describe, it, expect } from 'vitest'
import { providerDisabledReason } from './provider-eligibility'

const ranked = (ineligibleReasons: string[], minAgreementBytes = 0n) => ({ ineligibleReasons, minAgreementBytes })

describe('providerDisabledReason', () => {
  it('accepts a provider without ineligible reasons', () => {
    expect(providerDisabledReason(ranked([]))).toBeNull()
  })

  it('rejects every ineligible reason the SDK reports', () => {
    expect(providerDisabledReason(ranked(['NotAccepting']))).toBe('Not accepting')
    expect(providerDisabledReason(ranked(['InsufficientCapacity']))).toBe('Capacity full')
    expect(providerDisabledReason(ranked(['InsufficientStake']))).toBe('Stake too low')
    expect(providerDisabledReason(ranked(['PriceTooHigh']))).toBe('Price above your max')
    expect(providerDisabledReason(ranked(['DurationMismatch']))).toBe('Duration out of range')
  })

  it('shows the minimum for a request below min_agreement_bytes', () => {
    expect(providerDisabledReason(ranked(['BelowMinAgreementBytes'], 2048n))).toBe('Below minimum size (min 2 KB)')
  })

  it('shows the first reason when a provider fails several requirements', () => {
    expect(providerDisabledReason(ranked(['InsufficientStake', 'PriceTooHigh']))).toBe('Stake too low')
  })

  it('rejects an unknown reason with the raw reason name', () => {
    expect(providerDisabledReason(ranked(['SomeNewReason']))).toBe('SomeNewReason')
  })
})
