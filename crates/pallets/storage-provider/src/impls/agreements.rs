// SPDX-License-Identifier: Apache-2.0

use crate::*;
use frame_support::{
    pallet_prelude::*,
    traits::{Consideration, DefensiveSaturating},
};
use sp_runtime::{
    helpers_128bit::multiply_by_rational_with_rounding,
    traits::{CheckedAdd, CheckedMul, SaturatedConversion, Saturating, Zero},
    Rounding,
};
use storage_primitives::{AgreementId, BucketId, BucketTarget, EndAction, Visibility};

impl<T: Config> Pallet<T> {
    pub(crate) fn validate_duration(
        settings: &ProviderSettings<T>,
        duration: BlockNumberFor<T>,
    ) -> DispatchResult {
        ensure!(
            duration >= settings.min_duration,
            Error::<T>::DurationTooShort
        );
        ensure!(
            duration <= settings.max_duration,
            Error::<T>::DurationTooLong
        );
        Ok(())
    }

    pub(crate) fn calculate_payment(
        price_per_byte: BalanceOf<T>,
        max_bytes: u64,
        duration: BlockNumberFor<T>,
    ) -> Result<BalanceOf<T>, DispatchError> {
        // payment = price_per_byte * max_bytes * duration
        // Use saturated_from for type conversions
        let bytes_balance: BalanceOf<T> = max_bytes.saturated_into();
        let duration_u128: u128 = duration.saturated_into();
        let duration_balance: BalanceOf<T> = duration_u128.saturated_into();

        price_per_byte
            .checked_mul(&bytes_balance)
            .and_then(|p| p.checked_mul(&duration_balance))
            .ok_or(Error::<T>::ArithmeticOverflow.into())
    }

    /// The part of `payment_locked` for the blocks from `started_at` to `now`:
    /// `payment_locked × (now − started_at) / (expires_at − started_at)`,
    /// rounded down. The escrow can contain blocks paid at different prices,
    /// so the payment is a share of `payment_locked`. The caller must ensure
    /// `now < expires_at`; otherwise the result exceeds `payment_locked`.
    pub(crate) fn elapsed_payment(
        agreement: &StorageAgreement<T>,
        now: BlockNumberFor<T>,
    ) -> Result<BalanceOf<T>, DispatchError> {
        let term = agreement.expires_at.saturating_sub(agreement.started_at);
        let elapsed = now.saturating_sub(agreement.started_at);
        // Defensive: the error cannot occur when `started_at <= now <
        // expires_at`, because `term` is not zero and the result is at most
        // `payment_locked`.
        multiply_by_rational_with_rounding(
            agreement.payment_locked.saturated_into(),
            elapsed.saturated_into(),
            term.saturated_into(),
            Rounding::Down,
        )
        .map(SaturatedConversion::saturated_into)
        .ok_or(Error::<T>::ArithmeticOverflow.into())
    }

    /// Pays the provider `elapsed_payment` out of the owner's escrow and
    /// starts a new payment period at `now`. Returns the amount paid; the
    /// caller adds it to the provider's `lifetime_revenue`. The caller must
    /// ensure `now < expires_at`.
    pub(crate) fn settle_elapsed_period(
        provider: &T::AccountId,
        agreement: &mut StorageAgreement<T>,
        now: BlockNumberFor<T>,
    ) -> Result<BalanceOf<T>, DispatchError> {
        let payment = Self::elapsed_payment(agreement, now)?;
        Self::settle_payment(&agreement.owner, provider, payment)?;
        agreement.payment_locked = agreement.payment_locked.saturating_sub(payment);
        agreement.started_at = now;
        Ok(payment)
    }

    pub(crate) fn finalize_agreement(
        bucket_id: BucketId,
        provider: &T::AccountId,
        agreement: StorageAgreement<T>,
        action: EndAction,
        is_early: bool,
    ) -> DispatchResult {
        let (to_provider, to_burn) = match action {
            EndAction::Pay => (agreement.payment_locked, Zero::zero()),
            EndAction::Burn => (Zero::zero(), agreement.payment_locked),
        };

        // One of the two is the whole `payment_locked`, so this drains the
        // storage-fee part of the hold.
        Self::settle_payment(&agreement.owner, provider, to_provider)?;
        Self::burn_payment(&agreement.owner, to_burn)?;

        // A replica's unspent sync balance is escrowed alongside the fee; the
        // agreement record is about to go, so return it to the owner rather
        // than stranding it on hold.
        if let ProviderRole::Replica { sync_balance, .. } = &agreement.role {
            Self::release_payment(&agreement.owner, *sync_balance)?;
        }

        // Update provider stats
        Providers::<T>::mutate(provider, |maybe_provider| {
            if let Some(provider_info) = maybe_provider {
                Self::subtract_committed_bytes(provider_info, agreement.max_bytes);
                provider_info.stats.lifetime_revenue = provider_info
                    .stats
                    .lifetime_revenue
                    .saturating_add(to_provider);

                if to_burn > Zero::zero() {
                    provider_info.stats.agreements_burned =
                        provider_info.stats.agreements_burned.saturating_add(1);
                    provider_info.stats.amount_burned =
                        provider_info.stats.amount_burned.saturating_add(to_burn);
                } else {
                    provider_info.stats.agreements_not_extended = provider_info
                        .stats
                        .agreements_not_extended
                        .saturating_add(1);
                }
            }
        });

        // Remove from primary_providers if primary
        if matches!(agreement.role, ProviderRole::Primary) {
            Self::remove_primary_from_bucket(bucket_id, provider);

            let reason = if is_early {
                RemovalReason::AdminTerminated
            } else {
                RemovalReason::Expired
            };

            Self::deposit_event(Event::PrimaryProviderRemoved {
                bucket_id,
                provider: provider.clone(),
                reason,
            });
        }

        Self::remove_agreement(bucket_id, provider, agreement)?;

        Self::deposit_event(Event::AgreementEnded {
            bucket_id,
            provider: provider.clone(),
            payment_to_provider: to_provider,
            burned: to_burn,
        });

        Ok(())
    }

    /// Creates a bucket with `provider` as its first primary.
    ///
    /// The quote must name [`BucketTarget::New`]. The bucket is written only
    /// after the quote is accepted and the payment held.
    pub fn create_bucket_with_primary_internal(
        owner: &T::AccountId,
        provider: &T::AccountId,
        terms: AgreementTermsOf<T>,
        sig: &sp_runtime::MultiSignature,
        visibility: Visibility,
    ) -> Result<BucketId, DispatchError> {
        let accepted = Self::accept_quote(
            owner,
            provider,
            &terms,
            sig,
            BucketTarget::New,
            QuoteKind::Primary,
        )?;
        // min_providers = 1: the single primary signs every checkpoint.
        let (bucket_id, agreement_id) = Self::insert_bucket(owner, 1, visibility, |bucket| {
            bucket
                .primary_providers
                .try_push(provider.clone())
                .map_err(|_| Error::<T>::MaxPrimaryProvidersReached)?;
            Self::advance_agreement_id(bucket)
        })?;
        Self::insert_primary_agreement(bucket_id, agreement_id, owner, provider, terms, accepted)?;
        Ok(bucket_id)
    }

    /// Removes `provider` from `bucket.primary_providers` and its bit from the
    /// snapshot signer bitfield, so bit `i` still refers to
    /// `primary_providers[i]`.
    pub(crate) fn remove_primary_from_bucket(bucket_id: BucketId, provider: &T::AccountId) {
        Buckets::<T>::mutate(bucket_id, |maybe_bucket| {
            let Some(bucket) = maybe_bucket else {
                return;
            };
            let Some(pos) = bucket.primary_providers.iter().position(|p| p == provider) else {
                return;
            };
            bucket.primary_providers.remove(pos);
            if let Some(snapshot) = bucket.snapshot.as_mut() {
                if pos < snapshot.primary_signers.len() {
                    snapshot.primary_signers.remove(pos);
                }
            }
        });
    }

    /// Adds a primary provider to an existing bucket. `admin` must be a bucket
    /// admin; the quote must name [`BucketTarget::Existing`] with `bucket_id`.
    pub(crate) fn add_primary_provider_internal(
        admin: &T::AccountId,
        bucket_id: BucketId,
        provider: &T::AccountId,
        terms: AgreementTermsOf<T>,
        sig: &sp_runtime::MultiSignature,
    ) -> DispatchResult {
        let mut bucket = Buckets::<T>::get(bucket_id).ok_or(Error::<T>::BucketNotFound)?;
        Self::ensure_admin(admin, bucket_id)?;
        bucket
            .primary_providers
            .try_push(provider.clone())
            .map_err(|_| Error::<T>::MaxPrimaryProvidersReached)?;
        if let Some(snapshot) = bucket.snapshot.as_mut() {
            snapshot.primary_signers.push(false);
        }

        let accepted = Self::accept_quote(
            admin,
            provider,
            &terms,
            sig,
            BucketTarget::Existing(bucket_id),
            QuoteKind::Primary,
        )?;
        // Advance the copy written below, not the stored bucket.
        let agreement_id = Self::advance_agreement_id(&mut bucket)?;
        Buckets::<T>::insert(bucket_id, bucket);
        Self::insert_primary_agreement(bucket_id, agreement_id, admin, provider, terms, accepted)
    }

    /// Opens a replica agreement on an existing bucket. Anyone the provider
    /// quoted for may redeem it; the quote must name
    /// [`BucketTarget::Existing`] with `bucket_id` and contain
    /// `replica_params`.
    pub(crate) fn add_replica_provider_internal(
        owner: &T::AccountId,
        bucket_id: BucketId,
        provider: &T::AccountId,
        terms: AgreementTermsOf<T>,
        sig: &sp_runtime::MultiSignature,
    ) -> DispatchResult {
        let accepted = Self::accept_quote(
            owner,
            provider,
            &terms,
            sig,
            BucketTarget::Existing(bucket_id),
            QuoteKind::Replica,
        )?;
        let agreement_id = Self::take_agreement_id(bucket_id)?;
        let opened =
            Self::insert_agreement(bucket_id, agreement_id, owner, provider, &terms, accepted)?;

        Self::deposit_event(Event::ReplicaAgreementEstablished {
            bucket_id,
            agreement_id: opened.agreement_id,
            provider: provider.clone(),
            owner: owner.clone(),
            terms,
            payment_locked: opened.payment_locked,
            expires_at: opened.expires_at,
        });
        Ok(())
    }

    /// Checks owner, bucket target, `max_bytes > 0` and the validity window.
    /// Returns the current anchor block.
    fn validate_terms(
        owner: &T::AccountId,
        terms: &AgreementTermsOf<T>,
        target: BucketTarget,
    ) -> Result<BlockNumberFor<T>, DispatchError> {
        ensure!(&terms.owner == owner, Error::<T>::TermsOwnerMismatch);
        ensure!(terms.bucket == target, Error::<T>::TermsBucketMismatch);
        ensure!(terms.max_bytes > 0, Error::<T>::InvalidMaxBytesRequest);

        let anchor_block = Self::current_anchor_block();
        ensure!(terms.valid_until >= anchor_block, Error::<T>::TermsExpired);
        ensure!(
            terms.valid_until <= anchor_block.saturating_add(T::RequestTimeout::get()),
            Error::<T>::TermsValidityTooLong
        );

        Ok(anchor_block)
    }

    /// Runs the shared quote checks for `kind` and `target` (terms, bucket,
    /// signature, provider state, capacity), advances the owner's agreement
    /// nonce and holds the payment (plus the sync balance for a replica).
    /// Writes nothing else.
    fn accept_quote(
        owner: &T::AccountId,
        provider: &T::AccountId,
        terms: &AgreementTermsOf<T>,
        sig: &sp_runtime::MultiSignature,
        target: BucketTarget,
        kind: QuoteKind,
    ) -> Result<AcceptedQuote<T>, DispatchError> {
        let anchor_block = Self::validate_terms(owner, terms, target)?;
        if let BucketTarget::Existing(bucket_id) = target {
            ensure!(
                Buckets::<T>::contains_key(bucket_id),
                Error::<T>::BucketNotFound
            );
            ensure!(
                !StorageAgreements::<T>::contains_key(bucket_id, provider),
                Error::<T>::AgreementAlreadyExists
            );
        }

        // A replica's `sync_balance` is held with the payment;
        // `finalize_agreement` releases it.
        let (role, sync_balance) = match kind {
            QuoteKind::Primary => {
                ensure!(
                    terms.replica_params.is_none(),
                    Error::<T>::UnexpectedReplicaTerms
                );
                (ProviderRole::Primary, Zero::zero())
            }
            QuoteKind::Replica => {
                let replica = terms
                    .replica_params
                    .as_ref()
                    .ok_or(Error::<T>::MissingReplicaTerms)?;
                (
                    ProviderRole::Replica {
                        sync_balance: replica.sync_balance,
                        sync_price: replica.sync_price,
                        min_sync_interval: replica.min_sync_interval,
                        last_sync: None,
                    },
                    replica.sync_balance,
                )
            }
        };

        // Signature over `blake2_256(context | SCALE(terms))`, then the nonce:
        // it must match the owner's next expected value, and advancing it
        // makes a signed quote redeemable at most once.
        let provider_info = Providers::<T>::get(provider).ok_or(Error::<T>::ProviderNotFound)?;
        Self::verify_terms_signature(&provider_info, terms, sig, kind.context())?;
        AgreementNonces::<T>::try_mutate(owner, |next| -> DispatchResult {
            ensure!(terms.nonce == *next, Error::<T>::NonceMismatch);
            *next = next.saturating_add(1);
            Ok(())
        })?;

        match kind {
            QuoteKind::Primary => ensure!(
                provider_info.settings.accepting_primary,
                Error::<T>::ProviderNotAcceptingPrimary
            ),
            QuoteKind::Replica => ensure!(
                provider_info.settings.replica_sync_price.is_some(),
                Error::<T>::ProviderNotAcceptingReplicas
            ),
        }
        Self::check_capacity(&provider_info, terms)?;

        // Pay at the price the provider signed for.
        let payment =
            Self::calculate_payment(terms.price_per_byte, terms.max_bytes, terms.duration)?;
        let total_hold = payment
            .checked_add(&sync_balance)
            .ok_or(Error::<T>::ArithmeticOverflow)?;
        Self::hold_payment(owner, total_hold)?;

        Ok(AcceptedQuote {
            anchor_block,
            payment,
            role,
        })
    }

    /// Checks duration, minimum size, capacity and stake for `terms`.
    fn check_capacity(
        provider_info: &ProviderInfo<T>,
        terms: &AgreementTermsOf<T>,
    ) -> DispatchResult {
        Self::validate_duration(&provider_info.settings, terms.duration)?;
        ensure!(
            terms.max_bytes >= provider_info.settings.min_agreement_bytes,
            Error::<T>::MaxBytesBelowMinimum
        );
        // `insert_agreement` repeats this check when it writes the counter.
        // Checking here returns a capacity or stake error before the payment
        // hold can fail.
        Self::ensure_can_commit_bytes(provider_info, terms.max_bytes)?;
        Ok(())
    }

    /// Adds `additional_bytes` to the provider's `committed_bytes` after the
    /// checks of `ensure_can_commit_bytes`. Every extrinsic that raises
    /// `committed_bytes` uses this, so the check and the write use the same
    /// record.
    pub(crate) fn add_committed_bytes(
        provider_info: &mut ProviderInfo<T>,
        additional_bytes: u64,
    ) -> DispatchResult {
        provider_info.committed_bytes =
            Self::ensure_can_commit_bytes(provider_info, additional_bytes)?;
        Ok(())
    }

    /// Subtracts the `max_bytes` of a removed agreement from the provider's
    /// `committed_bytes`. The counter is the sum of the provider's agreements,
    /// so an underflow is a bug: it panics when debug assertions are enabled.
    /// Otherwise it logs an error and sets the counter to 0, so the agreement
    /// can still be removed.
    pub(crate) fn subtract_committed_bytes(provider_info: &mut ProviderInfo<T>, bytes: u64) {
        provider_info.committed_bytes = provider_info
            .committed_bytes
            .defensive_saturating_sub(bytes);
    }

    /// Returns the provider's `committed_bytes` with `additional_bytes` added.
    /// Fails if the sum overflows, exceeds a non-zero `max_capacity`, or needs
    /// more stake than the provider has.
    pub(crate) fn ensure_can_commit_bytes(
        provider_info: &ProviderInfo<T>,
        additional_bytes: u64,
    ) -> Result<u64, DispatchError> {
        let new_committed = provider_info
            .committed_bytes
            .checked_add(additional_bytes)
            .ok_or(Error::<T>::ArithmeticOverflow)?;
        if provider_info.settings.max_capacity > 0 {
            ensure!(
                new_committed <= provider_info.settings.max_capacity,
                Error::<T>::CapacityExceeded
            );
        }

        let bytes_as_balance: BalanceOf<T> = new_committed.saturated_into();
        let required_stake = T::MinStakePerByte::get()
            .checked_mul(&bytes_as_balance)
            .ok_or(Error::<T>::ArithmeticOverflow)?;
        ensure!(
            provider_info.stake >= required_stake,
            Error::<T>::InsufficientStakeForBytes
        );

        Ok(new_committed)
    }

    /// Deletes the agreement record and releases its storage deposit to the
    /// depositor. Every removal path goes through here.
    pub(crate) fn remove_agreement(
        bucket_id: BucketId,
        provider: &T::AccountId,
        agreement: StorageAgreement<T>,
    ) -> DispatchResult {
        StorageAgreements::<T>::remove(bucket_id, provider);
        Self::remove_agreement_owner(bucket_id, &agreement.owner);
        agreement.deposit.drop(&agreement.depositor)
    }

    /// Returns `bucket`'s next agreement id and advances the counter. Fails
    /// instead of wrapping: a reused id would make the commitments of the
    /// earlier agreement valid again. The caller writes `bucket` to storage.
    pub(crate) fn advance_agreement_id(
        bucket: &mut Bucket<T>,
    ) -> Result<AgreementId, DispatchError> {
        let agreement_id = bucket.next_agreement_id;
        bucket.next_agreement_id = AgreementId(
            agreement_id
                .0
                .checked_add(1)
                .ok_or(Error::<T>::ArithmeticOverflow)?,
        );
        Ok(agreement_id)
    }

    /// [`Pallet::advance_agreement_id`] on the stored bucket. A caller that
    /// writes its own copy of the bucket afterwards advances that copy instead.
    fn take_agreement_id(bucket_id: BucketId) -> Result<AgreementId, DispatchError> {
        Buckets::<T>::try_mutate(bucket_id, |maybe_bucket| {
            let bucket = maybe_bucket.as_mut().ok_or(Error::<T>::BucketNotFound)?;
            Self::advance_agreement_id(bucket)
        })
    }

    /// Counts one more agreement of `owner` on `bucket_id`.
    pub(crate) fn add_agreement_owner(bucket_id: BucketId, owner: &T::AccountId) {
        AgreementOwners::<T>::mutate(bucket_id, owner, |count| *count = count.saturating_add(1));
    }

    /// Counts one agreement less of `owner` on `bucket_id` and removes the
    /// entry at zero.
    pub(crate) fn remove_agreement_owner(bucket_id: BucketId, owner: &T::AccountId) {
        AgreementOwners::<T>::mutate_exists(bucket_id, owner, |count| {
            let remaining = count.unwrap_or(0).saturating_sub(1);
            *count = (remaining > 0).then_some(remaining);
        });
    }

    /// Stores the agreement an accepted quote pays for, holds its storage
    /// deposit on `owner` and updates the provider's counters. `agreement_id`
    /// must be unused in the bucket.
    fn insert_agreement(
        bucket_id: BucketId,
        agreement_id: AgreementId,
        owner: &T::AccountId,
        provider: &T::AccountId,
        terms: &AgreementTermsOf<T>,
        accepted: AcceptedQuote<T>,
    ) -> Result<OpenedAgreement<T>, DispatchError> {
        let AcceptedQuote {
            anchor_block,
            payment,
            role,
        } = accepted;
        let expires_at = anchor_block.saturating_add(terms.duration);

        Providers::<T>::try_mutate(provider, |maybe_provider| -> DispatchResult {
            let p = maybe_provider
                .as_mut()
                .ok_or(Error::<T>::ProviderNotFound)?;
            Self::add_committed_bytes(p, terms.max_bytes)?;
            p.stats.agreements_total = p.stats.agreements_total.saturating_add(1);
            p.stats.total_bytes_committed = p
                .stats
                .total_bytes_committed
                .saturating_add(terms.max_bytes);
            Ok(())
        })?;

        StorageAgreements::<T>::insert(
            bucket_id,
            provider,
            StorageAgreement {
                agreement_id,
                owner: owner.clone(),
                depositor: owner.clone(),
                max_bytes: terms.max_bytes,
                payment_locked: payment,
                price_per_byte: terms.price_per_byte,
                expires_at,
                extensions_blocked: false,
                role,
                started_at: anchor_block,
                deposit: T::StorageDeposit::new(owner, Self::agreement_footprint())?,
            },
        );
        Self::add_agreement_owner(bucket_id, owner);
        Ok(OpenedAgreement {
            agreement_id,
            payment_locked: payment,
            expires_at,
        })
    }

    /// [`Pallet::insert_agreement`] plus the primary events,
    /// `ProviderAddedToBucket` then `StorageAgreementEstablished`.
    fn insert_primary_agreement(
        bucket_id: BucketId,
        agreement_id: AgreementId,
        owner: &T::AccountId,
        provider: &T::AccountId,
        terms: AgreementTermsOf<T>,
        accepted: AcceptedQuote<T>,
    ) -> DispatchResult {
        let opened =
            Self::insert_agreement(bucket_id, agreement_id, owner, provider, &terms, accepted)?;
        Self::deposit_event(Event::ProviderAddedToBucket {
            bucket_id,
            provider: provider.clone(),
        });
        Self::deposit_event(Event::StorageAgreementEstablished {
            bucket_id,
            agreement_id: opened.agreement_id,
            provider: provider.clone(),
            owner: owner.clone(),
            terms,
            payment_locked: opened.payment_locked,
            expires_at: opened.expires_at,
        });
        Ok(())
    }
}

/// The agreement an extrinsic opens from a quote.
#[derive(Clone, Copy)]
enum QuoteKind {
    Primary,
    Replica,
}

impl QuoteKind {
    /// Domain-separation prefix the provider signed the terms under.
    fn context(self) -> &'static [u8] {
        match self {
            Self::Primary => storage_primitives::PRIMARY_TERM_CONTEXT,
            Self::Replica => storage_primitives::REPLICA_TERM_CONTEXT,
        }
    }
}

/// What `insert_agreement` stored, for the `*AgreementEstablished` events.
struct OpenedAgreement<T: Config> {
    agreement_id: AgreementId,
    payment_locked: BalanceOf<T>,
    expires_at: BlockNumberFor<T>,
}

/// Output of `accept_quote`, input to `insert_agreement`.
struct AcceptedQuote<T: Config> {
    anchor_block: BlockNumberFor<T>,
    payment: BalanceOf<T>,
    role: ProviderRole<BalanceOf<T>, BlockNumberFor<T>>,
}
