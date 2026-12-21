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

        // A challenge can open only before the agreement expires, not during
        // the settlement window.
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
            &agreement,
            snapshot.commitment,
            ChallengeKind::Checkpoint,
            target,
        )
    }

    /// Common entry for the three `challenge_*` extrinsics: validates
    /// the target, reserves the challenger's deposit, and stores the challenge
    /// under a stable `(deadline, index)` id.
    #[expect(
        clippy::too_many_arguments,
        reason = "shared by the three challenge extrinsics, which pass different subsets of these values"
    )]
    pub(crate) fn create_challenge(
        challenger: T::AccountId,
        bucket_id: BucketId,
        bucket: &Bucket<T>,
        provider: T::AccountId,
        agreement: &StorageAgreement<T>,
        commitment: Commitment,
        kind: ChallengeKind,
        target: ChunkLocation,
    ) -> Result<ChallengeId<BlockNumberFor<T>>, DispatchError> {
        ensure!(challenger != provider, Error::<T>::SelfChallenge);
        // The provider cannot answer a challenge on a leaf outside the
        // commitment, so the challenge would always end in a slash.
        ensure!(
            target.leaf_index < commitment.leaf_count,
            Error::<T>::LeafNotInCommitment
        );

        // Only authorized accounts can challenge a primary of a private
        // bucket. The public cannot read the data, and a response would put
        // private bytes on-chain. The check uses the provider's role in its
        // current agreement. Anyone can challenge a replica, because replica
        // content is public.
        if bucket.visibility == Visibility::Private
            && matches!(agreement.role, ProviderRole::Primary)
        {
            ensure!(
                Self::is_authorized_for_private(&challenger, bucket_id, bucket),
                Error::<T>::NotAuthorizedForPrivateBucket
            );
        }

        // The challenge stores the challenger tier, so membership or
        // agreement changes after creation do not change the deposit split
        // in `respond_to_challenge`.
        let authorized = Self::is_authorized(&challenger, bucket_id);

        let deposit: BalanceOf<T> = T::ChallengeDeposit::get();

        Self::hold_challenge_deposit(&challenger, deposit)?;

        let anchor_block = Self::current_anchor_block();
        let deadline = anchor_block.saturating_add(T::ChallengeTimeout::get());

        let challenge = Challenge {
            bucket_id,
            provider: provider.clone(),
            challenger: challenger.clone(),
            agreement_id: agreement.agreement_id,
            commitment,
            kind,
            target,
            deposit,
            authorized,
            created_at: anchor_block,
        };

        // `NextChallengeIndex(deadline)` counts every index allocated for the
        // deadline and never decrements, so it is an upper bound on the
        // challenges with that deadline.
        ensure!(
            NextChallengeIndex::<T>::get(deadline) < T::MaxChallengesPerDeadline::get(),
            Error::<T>::TooManyChallengesThisBlock
        );

        // The index does not change when another challenge with the same
        // deadline resolves, so the emitted `ChallengeId` stays valid until
        // this challenge resolves.
        let index = NextChallengeIndex::<T>::mutate(deadline, |n| {
            let i = *n;
            *n = n.saturating_add(1);
            i
        });
        Challenges::<T>::insert(deadline, index, &challenge);

        // `respond_to_challenge`, `cancel_challenge` and
        // `resolve_expired_challenge` each decrement this count once. While it
        // is above 0, `deregister_provider` fails, so the stake stays held.
        Providers::<T>::mutate(&provider, |maybe_provider| {
            if let Some(info) = maybe_provider {
                info.pending_challenges = info.pending_challenges.saturating_add(1);
            }
        });

        let challenge_id = ChallengeId { deadline, index };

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
    /// stake goes to `T::OnSlash`, the challenger's deposit is released in
    /// full (no reward), `challenges_failed` is bumped and `ChallengeSlashed`
    /// is emitted. If the provider has no record, the deposit is still
    /// released and the event reports a slashed amount of 0. Does not touch
    /// the pending counter; the caller does.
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

            let actually_slashed = Self::slash_stake(&challenge.provider, provider_info.stake);

            provider_info.stats.challenges_failed =
                provider_info.stats.challenges_failed.saturating_add(1);
            // The slash is best-effort. Subtract the amount slashed, so
            // `stake` matches any hold that remains.
            provider_info.stake = provider_info.stake.saturating_sub(actually_slashed);
            actually_slashed
        });

        Self::deposit_event(Event::ChallengeSlashed {
            challenge_id,
            provider: challenge.provider.clone(),
            slashed_amount,
        });
    }

    /// Marks one challenge against `provider` as resolved.
    pub(crate) fn decrement_pending(provider: &T::AccountId) {
        Providers::<T>::mutate(provider, |maybe_provider| {
            if let Some(info) = maybe_provider {
                info.pending_challenges = info.pending_challenges.saturating_sub(1);
            }
        });
    }

    /// End a challenge without a response and without a slash: release the
    /// whole deposit to the challenger and emit `ChallengeCancelled`. Does
    /// not touch the pending counter; the caller does.
    pub(crate) fn refund_cancelled_challenge(
        challenge: Challenge<T>,
        challenge_id: ChallengeId<BlockNumberFor<T>>,
    ) {
        Self::release_challenge_deposit(&challenge.challenger, challenge.deposit);
        Self::deposit_event(Event::ChallengeCancelled {
            challenge_id,
            bucket_id: challenge.bucket_id,
            provider: challenge.provider,
            challenger: challenge.challenger,
            deposit: challenge.deposit,
        });
    }
}
