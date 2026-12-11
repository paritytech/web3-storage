// SPDX-License-Identifier: GPL-3.0-only

import { formatBytes } from './index'

/** A provider as ranked by the SDK's `findMatchingProviders`. */
export interface ProviderEligibilityInput {
  /** Every requirement the provider fails; empty when the provider is eligible. */
  ineligibleReasons: readonly string[]
  minAgreementBytes: bigint
}

/**
 * Why a provider cannot take the requested agreement, or `null` when it can.
 * Pickers disable a row exactly when this returns text.
 */
export function providerDisabledReason(p: ProviderEligibilityInput): string | null {
  const reason = p.ineligibleReasons[0]
  switch (reason) {
    case undefined:
      return null
    case 'NotAccepting':
      return 'Not accepting'
    case 'InsufficientCapacity':
      return 'Capacity full'
    case 'InsufficientStake':
      return 'Stake too low'
    case 'BelowMinAgreementBytes':
      return `Below minimum size (min ${formatBytes(p.minAgreementBytes)})`
    case 'PriceTooHigh':
      return 'Price above your max'
    case 'DurationMismatch':
      return 'Duration out of range'
    default:
      return reason
  }
}
