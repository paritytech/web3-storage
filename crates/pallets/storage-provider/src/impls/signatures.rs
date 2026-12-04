// SPDX-License-Identifier: Apache-2.0

use crate::*;
use frame_support::pallet_prelude::*;
use sp_core::H256;
use sp_runtime::traits::Zero;
use storage_primitives::{AgreementId, BucketId, Commitment, CommitmentPayload};

/// Verify a signature against a bare account's own key bytes: on
/// AccountId32 runtimes the SCALE-encoded AccountId IS the public key,
/// and `MultiSignature::verify` handles every scheme against it.
/// `None` when the encoding is not 32 bytes — such a runtime has no
/// plain-account identity to verify against.
pub(crate) fn plain_account_verifies(
    signature: &sp_runtime::MultiSignature,
    message: &[u8],
    encoded_signer: &[u8],
) -> Option<bool> {
    use sp_runtime::traits::Verify;

    let bytes: [u8; 32] = encoded_signer.try_into().ok()?;
    Some(signature.verify(message, &sp_runtime::AccountId32::new(bytes)))
}

impl<T: Config> Pallet<T> {
    /// Derive the `AccountId32` that `MultiSignature::verify` compares
    /// against, from the provider's registered raw public key. The signature
    /// variant picks the derivation — `Eth` uses the revive-style keccak
    /// address mapping, not blake2, so it must not share the Ecdsa arm.
    fn expected_signer_account(
        public_key_bytes: &[u8],
        signature: &sp_runtime::MultiSignature,
    ) -> Result<sp_runtime::AccountId32, Error<T>> {
        use sp_runtime::{traits::IdentifyAccount, MultiSignature, MultiSigner};

        let signer = match signature {
            MultiSignature::Sr25519(_) => MultiSigner::Sr25519(
                sp_core::sr25519::Public::try_from(public_key_bytes)
                    .map_err(|_| Error::<T>::InvalidPublicKey)?,
            ),
            MultiSignature::Ed25519(_) => MultiSigner::Ed25519(
                sp_core::ed25519::Public::try_from(public_key_bytes)
                    .map_err(|_| Error::<T>::InvalidPublicKey)?,
            ),
            MultiSignature::Ecdsa(_) => MultiSigner::Ecdsa(
                sp_core::ecdsa::Public::try_from(public_key_bytes)
                    .map_err(|_| Error::<T>::InvalidPublicKey)?,
            ),
            MultiSignature::Eth(_) => MultiSigner::Eth(
                sp_core::ecdsa::KeccakPublic::try_from(public_key_bytes)
                    .map_err(|_| Error::<T>::InvalidPublicKey)?,
            ),
        };
        Ok(signer.into_account())
    }

    /// Verify a MultiSignature against an encoded message using stored public key.
    ///
    /// This:
    /// 1. Retrieves the provider's registered public key from storage
    /// 2. Reconstructs the appropriate public key type from raw bytes
    /// 3. Verifies the signature matches the message and public key
    ///
    /// Returns Error::InvalidSignature if verification fails.
    pub(crate) fn verify_signature(
        signature: &sp_runtime::MultiSignature,
        message: &[u8],
        signer: &T::AccountId,
    ) -> DispatchResult {
        use sp_runtime::traits::Verify;

        // Registered providers sign with their registered key. A plain
        // account (e.g. the bucket admin signing a deletion authorization
        // for the `Deleted` challenge defense) has no registry entry, so
        // its own key bytes are the verification identity.
        let Some(provider) = Providers::<T>::get(signer) else {
            return match plain_account_verifies(signature, message, &signer.encode()) {
                None => Err(Error::<T>::InvalidPublicKey.into()),
                Some(false) => Err(Error::<T>::InvalidSignature.into()),
                Some(true) => Ok(()),
            };
        };
        let account_id = Self::expected_signer_account(provider.public_key.as_slice(), signature)?;

        // Verify signature against the account ID
        let is_valid = signature.verify(message, &account_id);

        ensure!(is_valid, Error::<T>::InvalidSignature);

        Ok(())
    }

    /// Hash of this chain's block 0. The commitment and replica sync payloads
    /// contain it, so a signature made for another chain does not verify.
    pub(crate) fn genesis_hash() -> H256 {
        frame_system::Pallet::<T>::block_hash(BlockNumberFor::<T>::zero())
    }

    /// Verify `signer`'s signature over the [`CommitmentPayload`] for
    /// `commitment` under agreement `agreement_id` of `bucket_id` on this
    /// chain.
    pub(crate) fn verify_commitment_signature(
        bucket_id: BucketId,
        agreement_id: AgreementId,
        commitment: Commitment,
        signer: &T::AccountId,
        signature: &sp_runtime::MultiSignature,
    ) -> DispatchResult {
        let payload =
            CommitmentPayload::new(Self::genesis_hash(), bucket_id, agreement_id, commitment);
        Self::verify_signature(signature, &payload.encode(), signer)
    }

    /// Verify a provider signature over a SCALE-encoded
    /// [`AgreementTermsOf<T>`]. The signed payload is
    /// `blake2_256(context | terms.encode())`, where `context` is the
    /// domain-separation prefix for the redemption path
    /// ([`storage_primitives::PRIMARY_TERM_CONTEXT`] or
    /// [`storage_primitives::REPLICA_TERM_CONTEXT`]) — the caller, not
    /// the terms, decides it, so a quote signed for one flavour can
    /// never be redeemed as the other.
    pub(crate) fn verify_terms_signature(
        provider_info: &ProviderInfo<T>,
        terms: &AgreementTermsOf<T>,
        sig: &sp_runtime::MultiSignature,
        context: &[u8],
    ) -> DispatchResult {
        use sp_runtime::traits::Verify;

        let account_id = Self::expected_signer_account(provider_info.public_key.as_slice(), sig)?;

        let mut payload = context.to_vec();
        terms.encode_to(&mut payload);
        let hash = sp_io::hashing::blake2_256(&payload);
        ensure!(
            sig.verify(&hash[..], &account_id),
            Error::<T>::InvalidProviderSignature
        );
        Ok(())
    }
}
