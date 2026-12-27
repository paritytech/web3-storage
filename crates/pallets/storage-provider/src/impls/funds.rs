// SPDX-License-Identifier: Apache-2.0

//! Every movement of money this pallet makes, in one place.
//!
//! Each helper fixes a [`Precision`]; that is why they exist rather than being
//! inlined. The split is per [`HoldReason`], not per caller:
//!
//! * Stake and agreement money: [`Precision::Exact`], errors propagate. The
//!   bookkeeping says exactly what is held, so a shortfall is a broken
//!   invariant, not something to silently under-pay.
//! * Challenge money and slashes: [`Precision::BestEffort`], infallible.
//!   `slash_provider_for_failed_challenge` records what actually moved
//!   instead of failing the resolution.

use crate::*;
use frame_support::{
    pallet_prelude::*,
    traits::{
        fungible::{Balanced, BalancedHold, MutateHold},
        tokens::{Fortitude, Precision, Preservation, Restriction},
        OnUnbalanced,
    },
};
use sp_runtime::{traits::Zero, Saturating, TokenError};

impl<T: Config> Pallet<T> {
    /// Hold a provider's collateral.
    pub(crate) fn hold_stake(who: &T::AccountId, amount: BalanceOf<T>) -> DispatchResult {
        T::Currency::hold(&HoldReason::ProviderStake.into(), who, amount)
    }

    /// Return collateral once the provider is no longer slashable.
    pub(crate) fn release_stake(who: &T::AccountId, amount: BalanceOf<T>) -> DispatchResult {
        Self::release_exact(&HoldReason::ProviderStake.into(), who, amount)
    }

    /// Escrow a client's prepaid storage fee.
    pub(crate) fn hold_payment(who: &T::AccountId, amount: BalanceOf<T>) -> DispatchResult {
        T::Currency::hold(&HoldReason::AgreementPayment.into(), who, amount)
    }

    /// Escrow for an agreement on behalf of `payer`.
    ///
    /// Anyone can call `extend_agreement` and `top_up_replica_sync_balance`,
    /// but settlement always pays from the owner's hold. A third party's funds
    /// therefore move to the owner first, so the hold and `payment_locked`
    /// are on the same account.
    pub(crate) fn hold_payment_from(
        payer: &T::AccountId,
        owner: &T::AccountId,
        amount: BalanceOf<T>,
    ) -> DispatchResult {
        if amount.is_zero() {
            return Ok(());
        }
        if payer == owner {
            return Self::hold_payment(owner, amount);
        }
        // One call, so the amount never becomes free balance on the owner's
        // account.
        T::Currency::transfer_and_hold(
            &HoldReason::AgreementPayment.into(),
            payer,
            owner,
            amount,
            Precision::Exact,
            Preservation::Preserve,
            Fortitude::Polite,
        )
        .map(|_| ())
    }

    /// Return escrowed fee to the owner.
    pub(crate) fn release_payment(who: &T::AccountId, amount: BalanceOf<T>) -> DispatchResult {
        Self::release_exact(&HoldReason::AgreementPayment.into(), who, amount)
    }

    /// Pay escrowed fee out to `dest`. Atomic, so the funds are never briefly
    /// spendable mid-settlement.
    pub(crate) fn settle_payment(
        owner: &T::AccountId,
        dest: &T::AccountId,
        amount: BalanceOf<T>,
    ) -> DispatchResult {
        if amount.is_zero() {
            return Ok(());
        }
        T::Currency::transfer_on_hold(
            &HoldReason::AgreementPayment.into(),
            owner,
            dest,
            amount,
            Precision::Exact,
            Restriction::Free,
            Fortitude::Polite,
        )
        .map(|_| ())
    }

    /// Burn escrowed fee: move it from the owner's hold to `T::OnBurn`.
    pub(crate) fn burn_payment(owner: &T::AccountId, amount: BalanceOf<T>) -> DispatchResult {
        if amount.is_zero() {
            return Ok(());
        }
        let (credit, not_burned) =
            T::Currency::slash(&HoldReason::AgreementPayment.into(), owner, amount);
        ensure!(not_burned.is_zero(), TokenError::FundsUnavailable);
        T::OnBurn::on_unbalanced(credit);
        Ok(())
    }

    /// Take `T::BurnPremium` of `burned`, rounded up, from `caller`'s free
    /// balance and give it to `T::OnBurn`. Fails unless the free balance
    /// covers the premium and the existential deposit.
    pub(crate) fn burn_premium(caller: &T::AccountId, burned: BalanceOf<T>) -> DispatchResult {
        let premium = T::BurnPremium::get().mul_ceil(burned);
        if premium.is_zero() {
            return Ok(());
        }
        let credit = T::Currency::withdraw(
            caller,
            premium,
            Precision::Exact,
            Preservation::Preserve,
            Fortitude::Polite,
        )?;
        T::OnBurn::on_unbalanced(credit);
        Ok(())
    }

    /// Move an agreement's escrow to a new owner, keeping it on hold, so the
    /// hold and `StorageAgreement::owner` never point at different accounts.
    pub(crate) fn transfer_payment_on_hold(
        from: &T::AccountId,
        to: &T::AccountId,
        amount: BalanceOf<T>,
    ) -> DispatchResult {
        if amount.is_zero() {
            return Ok(());
        }
        T::Currency::transfer_on_hold(
            &HoldReason::AgreementPayment.into(),
            from,
            to,
            amount,
            Precision::Exact,
            Restriction::OnHold,
            Fortitude::Polite,
        )
        .map(|_| ())
    }

    /// Hold a challenger's anti-spam deposit.
    pub(crate) fn hold_challenge_deposit(
        who: &T::AccountId,
        amount: BalanceOf<T>,
    ) -> DispatchResult {
        T::Currency::hold(&HoldReason::ChallengeDeposit.into(), who, amount)
    }

    /// Refund a challenger's deposit.
    pub(crate) fn release_challenge_deposit(who: &T::AccountId, amount: BalanceOf<T>) {
        let _ = T::Currency::release(
            &HoldReason::ChallengeDeposit.into(),
            who,
            amount,
            Precision::BestEffort,
        );
    }

    /// Split a challenger's deposit after a defended challenge: pay the
    /// provider its share from the held deposit and give the rest back to
    /// the challenger. If some part could not be moved (should not happen),
    /// it also goes back to the challenger, so nothing stays on hold.
    /// Returns what actually reached the provider.
    pub(crate) fn settle_challenge_deposit(
        challenger: &T::AccountId,
        provider: &T::AccountId,
        deposit: BalanceOf<T>,
        provider_share: BalanceOf<T>,
    ) -> BalanceOf<T> {
        let moved = if provider_share.is_zero() {
            Zero::zero()
        } else {
            T::Currency::transfer_on_hold(
                &HoldReason::ChallengeDeposit.into(),
                challenger,
                provider,
                provider_share,
                Precision::BestEffort,
                Restriction::Free,
                Fortitude::Polite,
            )
            .unwrap_or_else(|_| Zero::zero())
        };
        Self::release_challenge_deposit(challenger, deposit.saturating_sub(moved));
        moved
    }

    /// Slash held collateral and give it to `T::OnSlash`. Returns what was
    /// slashed, for the caller to write back to `ProviderInfo::stake`.
    pub(crate) fn slash_stake(who: &T::AccountId, amount: BalanceOf<T>) -> BalanceOf<T> {
        if amount.is_zero() {
            return Zero::zero();
        }
        let (credit, not_slashed) =
            T::Currency::slash(&HoldReason::ProviderStake.into(), who, amount);
        T::OnSlash::on_unbalanced(credit);
        amount.saturating_sub(not_slashed)
    }

    fn release_exact(
        reason: &T::RuntimeHoldReason,
        who: &T::AccountId,
        amount: BalanceOf<T>,
    ) -> DispatchResult {
        if amount.is_zero() {
            return Ok(());
        }
        T::Currency::release(reason, who, amount, Precision::Exact).map(|_| ())
    }
}
