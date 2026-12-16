// SPDX-License-Identifier: Apache-2.0

use crate::*;
use frame_support::pallet_prelude::*;
use sp_core::H256;
use sp_runtime::traits::{Saturating, Zero};
use storage_primitives::{BucketId, ChunkLocation, Commitment, MmrProof, Visibility};

impl<T: Config> Pallet<T> {
    /// Check that `mmr_proof` proves the challenged leaf under the challenged
    /// commitment, and return the leaf's `data_root` and chunk count.
    /// `InvalidProof` when the proof does not verify or the leaf's
    /// `leaf_version` is unknown.
    pub(crate) fn verify_challenged_leaf(
        challenge: &Challenge<T>,
        mmr_proof: MmrProof,
    ) -> Result<(H256, u64), Error<T>> {
        let data_root = mmr_proof.leaf.data_root;
        let chunk_count = mmr_proof
            .leaf
            .chunk_count()
            .ok_or(Error::<T>::InvalidProof)?;
        ensure!(
            storage_primitives::verify_mmr_proof(
                mmr_proof,
                challenge.target.leaf_index,
                &challenge.commitment,
            ),
            Error::<T>::InvalidProof
        );
        Ok((data_root, chunk_count))
    }

    /// Open a challenge against `provider`'s signature on the bucket's current
    /// snapshot and return the new challenge's id. Shared by the
    /// `challenge_checkpoint` call and the precompile, which hands the id back
    /// to the contract.
    pub fn do_challenge_checkpoint(
        who: T::AccountId,
        bucket_id: BucketId,
        provider: T::AccountId,
        target: ChunkLocation,
    ) -> Result<ChallengeId<BlockNumberFor<T>>, DispatchError> {
        let bucket = Buckets::<T>::get(bucket_id).ok_or(Error::<T>::BucketNotFound)?;
        let snapshot = bucket.snapshot.as_ref().ok_or(Error::<T>::NoSnapshot)?;

        let provider_idx = bucket
            .primary_providers
            .iter()
            .position(|p| p == &provider)
            .ok_or(Error::<T>::ProviderNotInSnapshot)?;
        ensure!(
            snapshot
                .primary_signers
                .get(provider_idx)
                .is_some_and(|signed| *signed),
            Error::<T>::ProviderNotInSnapshot
        );

        // A challenge can only open while the agreement is live (not into the
        // settlement window), so an expired checkpoint can no longer be
        // challenged.
        let agreement = StorageAgreements::<T>::get(bucket_id, &provider)
            .ok_or(Error::<T>::AgreementNotFound)?;
        ensure!(
            Self::current_anchor_block() < agreement.expires_at,
            Error::<T>::AgreementExpired
        );

        Self::create_challenge(
            who,
            bucket_id,
            &bucket,
            provider,
            &agreement.role,
            snapshot.commitment,
            ChallengeKind::Checkpoint,
            target,
        )
    }

    /// Common entry for the three `challenge_*` extrinsics: validates
    /// the target, reserves the challenger's deposit, and stores the challenge
    /// under a stable `(deadline, index)` id.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create_challenge(
        challenger: T::AccountId,
        bucket_id: BucketId,
        bucket: &Bucket<T>,
        provider: T::AccountId,
        provider_role: &ProviderRole<BalanceOf<T>, BlockNumberFor<T>>,
        commitment: Commitment,
        kind: ChallengeKind,
        target: ChunkLocation,
    ) -> Result<ChallengeId<BlockNumberFor<T>>, DispatchError> {
        ensure!(challenger != provider, Error::<T>::SelfChallenge);
        // A challenge on a leaf the commitment does not cover has no defense
        // and would resolve only by timeout slash.
        ensure!(
            target.leaf_index < commitment.leaf_count,
            Error::<T>::LeafNotInCommitment
        );

        // Private-bucket gate: the public has no legitimate reliance on data
        // it cannot read, and must not be able to force private bytes
        // on-chain via the response. Keyed on the challenged provider's role
        // in its *current* agreement; replicas stay challengeable by anyone
        // (their content is public — the anti-censorship guarantee).
        if bucket.visibility == Visibility::Private
            && matches!(provider_role, ProviderRole::Primary)
        {
            ensure!(
                Self::is_authorized_for_private(&challenger, bucket_id, bucket),
                Error::<T>::NotAuthorizedForPrivateBucket
            );
        }

        // Challenger tier, evaluated once here and snapshotted in the
        // challenge: membership/agreement changes between creation and
        // response cannot alter the fee split in `respond_to_challenge`.
        let authorized = Self::is_authorized(&challenger, bucket_id);

        // Deposit comes from `T::ChallengeDeposit` — a runtime constant
        // sized to make spam expensive without pricing out legitimate
        // challengers. Previously hardcoded `100u32` (1e-10 of a token
        // at 12 decimals), which made challenge spam effectively free.
        let deposit: BalanceOf<T> = T::ChallengeDeposit::get();

        Self::hold_challenge_deposit(&challenger, deposit)?;

        let anchor_block = Self::current_anchor_block();
        let deadline = anchor_block.saturating_add(T::ChallengeTimeout::get());

        let challenge = Challenge {
            bucket_id,
            provider: provider.clone(),
            challenger: challenger.clone(),
            commitment,
            kind,
            target,
            deposit,
            authorized,
            created_at: anchor_block,
        };

        // Cap the number of challenges that can share this deadline.
        // `NextChallengeIndex(deadline)` is the count ever allocated for that
        // deadline and is never decremented, so it is a tight upper bound.
        ensure!(
            NextChallengeIndex::<T>::get(deadline) < T::MaxChallengesPerDeadline::get(),
            Error::<T>::TooManyChallengesThisBlock
        );

        // Allocate a stable per-deadline index. Unlike the old
        // `Vec`-position scheme, this counter is never decremented when a
        // sibling challenge resolves, so the `ChallengeId` we emit stays
        // valid for the life of the challenge.
        let index = NextChallengeIndex::<T>::mutate(deadline, |n| {
            let i = *n;
            *n = n.saturating_add(1);
            i
        });
        let challenge_id = ChallengeId { deadline, index };
        Challenges::<T>::insert(deadline, index, &challenge);
        ProviderChallenges::<T>::insert(&provider, challenge_id, ());
        ChallengerChallenges::<T>::insert(&challenger, challenge_id, ());

        // Bump the pending-challenge counters. These are decremented
        // exactly once per resolution (defended in `respond_to_challenge`,
        // withdrawn in `cancel_challenge`, or timed out in
        // `resolve_expired_challenge`). The per-provider count gates
        // `deregister_provider`; the per-bucket count gates agreement teardown.
        // Both stop a provider from escaping a live challenge.
        Providers::<T>::mutate(&provider, |maybe_provider| {
            if let Some(info) = maybe_provider {
                info.pending_challenges = info.pending_challenges.saturating_add(1);
            }
        });
        PendingChallengesByBucket::<T>::mutate(bucket_id, &provider, |n| *n = n.saturating_add(1));

        Self::deposit_event(Event::ChallengeCreated {
            challenge_id,
            bucket_id,
            provider,
            challenger,
            respond_by: deadline,
        });

        Ok(challenge_id)
    }

    /// Slash a provider for a challenge that expired unanswered: the whole
    /// stake goes to the Treasury, the challenger's deposit is released in
    /// full (no reward), `challenges_failed` is bumped and `ChallengeSlashed`
    /// is emitted. If the provider has no record, the deposit is still
    /// released and the event reports a slashed amount of 0. Does not touch
    /// the pending counters; the caller does.
    pub(crate) fn slash_provider_for_failed_challenge(
        challenge: &Challenge<T>,
        challenge_id: ChallengeId<BlockNumberFor<T>>,
    ) {
        // Release the deposit first: it does not depend on the provider record.
        Self::release_challenge_deposit(&challenge.challenger, challenge.deposit);

        let slashed_amount = Providers::<T>::mutate(&challenge.provider, |maybe_provider| {
            let Some(provider_info) = maybe_provider else {
                return Zero::zero();
            };

            // Slash the provider's entire held stake into the Treasury rather
            // than burning it, keeping total issuance whole.
            let actually_slashed =
                Self::slash_stake_to_treasury(&challenge.provider, provider_info.stake);

            provider_info.stats.challenges_failed =
                provider_info.stats.challenges_failed.saturating_add(1);
            // BestEffort slash: record what actually moved, so a residual hold
            // can never go unaccounted. An under-slash (ruled out by
            // `try_state`) would keep `remove_slashed` gated on purpose —
            // bookkeeping honesty over guaranteed cleanup.
            provider_info.stake = provider_info.stake.saturating_sub(actually_slashed);
            actually_slashed
        });

        Self::deposit_event(Event::ChallengeSlashed {
            challenge_id,
            provider: challenge.provider.clone(),
            slashed_amount,
        });
    }

    /// Resolves a challenge: removes it from `Challenges` and both reverse
    /// indexes and decrements the pending counters. `ChallengeNotFound` when
    /// no such challenge exists. The caller handles the deposit.
    pub(crate) fn remove_challenge(
        challenge_id: ChallengeId<BlockNumberFor<T>>,
    ) -> Result<Challenge<T>, Error<T>> {
        let challenge = Challenges::<T>::take(challenge_id.deadline, challenge_id.index)
            .ok_or(Error::<T>::ChallengeNotFound)?;
        ProviderChallenges::<T>::remove(&challenge.provider, challenge_id);
        ChallengerChallenges::<T>::remove(&challenge.challenger, challenge_id);
        Self::decrement_pending(challenge.bucket_id, &challenge.provider);
        Ok(challenge)
    }

    /// Marks one challenge against `provider` on `bucket_id` as resolved.
    /// A per-bucket counter that reaches 0 is deleted, so the map only
    /// contains providers with an open challenge on the bucket.
    pub(crate) fn decrement_pending(bucket_id: BucketId, provider: &T::AccountId) {
        Providers::<T>::mutate(provider, |maybe_provider| {
            if let Some(info) = maybe_provider {
                info.pending_challenges = info.pending_challenges.saturating_sub(1);
            }
        });
        PendingChallengesByBucket::<T>::mutate_exists(
            bucket_id,
            provider,
            Self::decrement_or_delete,
        );
    }

    fn decrement_or_delete(count: &mut Option<u32>) {
        *count = count.and_then(|n| n.checked_sub(1)).filter(|n| *n > 0);
    }

    /// Fails while any provider has an open challenge on `bucket_id`.
    pub(crate) fn ensure_no_pending_challenge(bucket_id: BucketId) -> DispatchResult {
        ensure!(
            PendingChallengesByBucket::<T>::iter_key_prefix(bucket_id)
                .next()
                .is_none(),
            Error::<T>::BucketHasPendingChallenge
        );
        Ok(())
    }
}
