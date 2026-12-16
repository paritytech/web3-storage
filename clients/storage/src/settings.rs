// SPDX-License-Identifier: Apache-2.0

//! Provider settings checks.

use crate::ProviderSettings;

/// Why a provider registration or a [`ProviderSettings`] value is rejected.
/// The settings variants are the `StorageProvider` pallet errors of the same
/// name.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SettingsError {
    /// The provider's multiaddr is empty.
    #[error("multiaddr must not be empty")]
    EmptyMultiaddr,
    /// The provider's stake is zero.
    #[error("stake must be greater than zero")]
    ZeroStake,
    /// `min_duration` is above `max_duration`.
    #[error("min_duration {min_duration} exceeds max_duration {max_duration}")]
    MinDurationExceedsMaxDuration {
        /// The rejected minimum.
        min_duration: u32,
        /// The rejected maximum.
        max_duration: u32,
    },
    /// A limited `max_capacity` is below the bytes already committed.
    #[error("max_capacity {max_capacity} is below the {committed_bytes} bytes already committed")]
    CapacityBelowCommitted {
        /// The rejected capacity.
        max_capacity: u64,
        /// Bytes committed across live agreements.
        committed_bytes: u64,
    },
    /// `min_agreement_bytes` is above a limited `max_capacity`.
    #[error("min_agreement_bytes {min_agreement_bytes} exceeds max_capacity {max_capacity}")]
    MinAgreementBytesExceedsMaxCapacity {
        /// The rejected minimum.
        min_agreement_bytes: u64,
        /// The capacity it exceeds.
        max_capacity: u64,
    },
    /// The stake cannot back a limited `max_capacity`: it is below
    /// `max_capacity * min_stake_per_byte`.
    #[error(
        "stake {stake} cannot back max_capacity {max_capacity}: {required_stake} required at {min_stake_per_byte} per byte"
    )]
    InsufficientStakeForCapacity {
        /// The locked stake.
        stake: u128,
        /// The rejected capacity.
        max_capacity: u64,
        /// The chain's minimum stake per byte.
        min_stake_per_byte: u128,
        /// `max_capacity * min_stake_per_byte`.
        required_stake: u128,
    },
    /// `max_capacity * min_stake_per_byte` does not fit a balance.
    #[error(
        "max_capacity {max_capacity} at {min_stake_per_byte} per byte overflows the required stake"
    )]
    ArithmeticOverflow {
        /// The rejected capacity.
        max_capacity: u64,
        /// The chain's minimum stake per byte.
        min_stake_per_byte: u128,
    },
}

impl ProviderSettings {
    /// The pallet's `validate_settings`, applied before a transaction is
    /// submitted: `min_duration <= max_duration`, and, when `max_capacity`
    /// is limited (non-zero), `max_capacity >= committed_bytes`,
    /// `min_agreement_bytes <= max_capacity`, and
    /// `stake >= max_capacity * min_stake_per_byte`. Checks run in the
    /// pallet's order, so the first error reported is the one the chain
    /// would report.
    ///
    /// Before those, it rejects an empty `multiaddr` and a zero `stake`.
    ///
    /// `multiaddr`, `committed_bytes` and `stake` are the provider's values:
    /// the registration input for a new provider, the on-chain record for a
    /// registered one. `min_stake_per_byte` is the chain's `MinStakePerByte`
    /// parameter.
    pub fn validate(
        &self,
        multiaddr: &str,
        committed_bytes: u64,
        stake: u128,
        min_stake_per_byte: u128,
    ) -> Result<(), SettingsError> {
        if multiaddr.is_empty() {
            return Err(SettingsError::EmptyMultiaddr);
        }
        if stake == 0 {
            return Err(SettingsError::ZeroStake);
        }
        if self.min_duration > self.max_duration {
            return Err(SettingsError::MinDurationExceedsMaxDuration {
                min_duration: self.min_duration,
                max_duration: self.max_duration,
            });
        }
        if self.max_capacity == 0 {
            return Ok(());
        }
        if self.max_capacity < committed_bytes {
            return Err(SettingsError::CapacityBelowCommitted {
                max_capacity: self.max_capacity,
                committed_bytes,
            });
        }
        if self.min_agreement_bytes > self.max_capacity {
            return Err(SettingsError::MinAgreementBytesExceedsMaxCapacity {
                min_agreement_bytes: self.min_agreement_bytes,
                max_capacity: self.max_capacity,
            });
        }
        let required_stake = min_stake_per_byte
            .checked_mul(u128::from(self.max_capacity))
            .ok_or(SettingsError::ArithmeticOverflow {
                max_capacity: self.max_capacity,
                min_stake_per_byte,
            })?;
        if stake < required_stake {
            return Err(SettingsError::InsufficientStakeForCapacity {
                stake,
                max_capacity: self.max_capacity,
                min_stake_per_byte,
                required_stake,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN_STAKE_PER_BYTE: u128 = 1_000;
    const CAPACITY: u64 = 1_000;
    const STAKE: u128 = 1_000_000;

    fn settings() -> ProviderSettings {
        ProviderSettings {
            price_per_byte: 1,
            min_duration: 10,
            max_duration: 100,
            accepting_primary: true,
            replica_sync_price: None,
            accepting_extensions: true,
            max_capacity: CAPACITY,
            min_agreement_bytes: 10,
        }
    }

    fn validate(
        settings: &ProviderSettings,
        committed_bytes: u64,
        stake: u128,
    ) -> Result<(), SettingsError> {
        settings.validate(
            "/ip4/127.0.0.1/tcp/3333",
            committed_bytes,
            stake,
            MIN_STAKE_PER_BYTE,
        )
    }

    /// The pallet accepts each limit at its boundary value. A stricter client
    /// check would reject settings the chain accepts.
    #[test]
    fn accepts_settings_at_every_limit() {
        let settings = ProviderSettings {
            min_duration: 100,
            max_duration: 100,
            min_agreement_bytes: CAPACITY,
            ..settings()
        };
        assert_eq!(validate(&settings, CAPACITY, STAKE), Ok(()));
    }

    /// A `max_capacity` of 0 is unlimited in the pallet: the committed
    /// bytes, the minimum agreement size and the stake do not limit it.
    #[test]
    fn unlimited_capacity_has_no_capacity_checks() {
        let settings = ProviderSettings {
            max_capacity: 0,
            min_agreement_bytes: 10,
            ..settings()
        };
        assert_eq!(validate(&settings, 5_000, 1), Ok(()));
    }

    /// Each rule rejects the first value past its limit with the error of
    /// the pallet rule it copies, so the operator reads the reason without
    /// paying the fee of a rejected transaction.
    #[test]
    fn rejects_settings_past_each_limit() {
        let inverted = ProviderSettings {
            min_duration: 101,
            ..settings()
        };
        assert_eq!(
            validate(&inverted, 0, STAKE),
            Err(SettingsError::MinDurationExceedsMaxDuration {
                min_duration: 101,
                max_duration: 100,
            })
        );

        assert_eq!(
            validate(&settings(), CAPACITY + 1, STAKE),
            Err(SettingsError::CapacityBelowCommitted {
                max_capacity: CAPACITY,
                committed_bytes: CAPACITY + 1,
            })
        );

        let oversized_minimum = ProviderSettings {
            min_agreement_bytes: CAPACITY + 1,
            ..settings()
        };
        assert_eq!(
            validate(&oversized_minimum, 0, STAKE),
            Err(SettingsError::MinAgreementBytesExceedsMaxCapacity {
                min_agreement_bytes: CAPACITY + 1,
                max_capacity: CAPACITY,
            })
        );

        assert_eq!(
            validate(&settings(), 0, STAKE - 1),
            Err(SettingsError::InsufficientStakeForCapacity {
                stake: STAKE - 1,
                max_capacity: CAPACITY,
                min_stake_per_byte: MIN_STAKE_PER_BYTE,
                required_stake: STAKE,
            })
        );

        let largest = ProviderSettings {
            max_capacity: u64::MAX,
            ..settings()
        };
        assert_eq!(
            largest.validate("/ip4/127.0.0.1/tcp/3333", 0, u128::MAX, u128::MAX),
            Err(SettingsError::ArithmeticOverflow {
                max_capacity: u64::MAX,
                min_stake_per_byte: u128::MAX,
            })
        );
    }

    /// The pallet checks the durations, then the committed bytes, then the
    /// minimum agreement size, then the stake. The error must be the one the
    /// chain would report for the same settings.
    #[test]
    fn reports_the_first_failing_rule_in_pallet_order() {
        let mut settings = ProviderSettings {
            min_duration: 101,
            min_agreement_bytes: CAPACITY + 1,
            ..settings()
        };
        let committed_bytes = CAPACITY + 1;
        let stake = STAKE - 1;

        assert!(matches!(
            validate(&settings, committed_bytes, stake),
            Err(SettingsError::MinDurationExceedsMaxDuration { .. })
        ));
        settings.min_duration = 10;
        assert!(matches!(
            validate(&settings, committed_bytes, stake),
            Err(SettingsError::CapacityBelowCommitted { .. })
        ));
        assert!(matches!(
            validate(&settings, 0, stake),
            Err(SettingsError::MinAgreementBytesExceedsMaxCapacity { .. })
        ));
        settings.min_agreement_bytes = 10;
        assert!(matches!(
            validate(&settings, 0, stake),
            Err(SettingsError::InsufficientStakeForCapacity { .. })
        ));
    }
}
