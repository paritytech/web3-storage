// SPDX-License-Identifier: Apache-2.0

use crate::*;
use frame_support::pallet_prelude::*;
use sp_core::H256;
use sp_runtime::traits::Zero;
use storage_primitives::{AgreementId, BucketId, Commitment, CommitmentPayload};

/// Verify a signature against a bare account's own key bytes: on
/// AccountId32 runtimes the SCALE-encoded AccountId IS the public key,
/// and `MultiSignature::verify` handles every scheme against it.
/// `false` when the encoding is not 32 bytes - such a runtime has no
/// plain-account identity to verify against.
pub(crate) fn plain_account_verifies(
    signature: &sp_runtime::MultiSignature,
    message: &[u8],
    encoded_signer: &[u8],
) -> bool {
    use sp_runtime::traits::Verify;

    let Ok(bytes) = <[u8; 32]>::try_from(encoded_signer) else {
        return false;
    };
    signature.verify(message, &sp_runtime::AccountId32::new(bytes))
}

impl<T: Config> Pallet<T> {
    /// Derive the `AccountId32` that `MultiSignature::verify` compares
    /// against, from the provider's registered raw public key. The signature
    /// variant selects the derivation. `Eth` uses the revive keccak address
    /// mapping instead of blake2, so it needs its own match arm, separate
    /// from Ecdsa.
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

    /// Verify `signature` over `message` against the registered public key of
    /// the provider `signer`. `ProviderNotFound` if `signer` is not
    /// registered, `InvalidPublicKey` if the key does not fit the signature
    /// scheme, `InvalidSignature` if the signature does not verify.
    pub(crate) fn verify_signature(
        signature: &sp_runtime::MultiSignature,
        message: &[u8],
        signer: &T::AccountId,
    ) -> DispatchResult {
        let provider = Providers::<T>::get(signer).ok_or(Error::<T>::ProviderNotFound)?;
        ensure!(
            Self::verifies_with_key(signature, message, &provider.public_key)?,
            Error::<T>::InvalidSignature
        );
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

    /// Verify a signature by an account that may also be a registered
    /// provider, such as a bucket admin: accept the account's own key or its
    /// registered provider key.
    pub(crate) fn verify_account_signature(
        signature: &sp_runtime::MultiSignature,
        message: &[u8],
        signer: &T::AccountId,
    ) -> bool {
        plain_account_verifies(signature, message, &signer.encode())
            || Providers::<T>::get(signer).is_some_and(|provider| {
                Self::verifies_with_key(signature, message, &provider.public_key).unwrap_or(false)
            })
    }

    /// Whether `signature` over `message` verifies against `public_key`.
    /// `InvalidPublicKey` if the key does not fit the signature scheme.
    fn verifies_with_key(
        signature: &sp_runtime::MultiSignature,
        message: &[u8],
        public_key: &[u8],
    ) -> Result<bool, Error<T>> {
        use sp_runtime::traits::Verify;
        let account = Self::expected_signer_account(public_key, signature)?;
        Ok(signature.verify(message, &account))
    }

    /// Verify a provider signature over a SCALE-encoded
    /// [`AgreementTermsOf<T>`]. The signed payload is
    /// `blake2_256(context | terms.encode())`, where `context` is the
    /// domain-separation prefix for the redemption path
    /// ([`storage_primitives::PRIMARY_TERM_CONTEXT`] or
    /// [`storage_primitives::REPLICA_TERM_CONTEXT`]). The caller selects the
    /// context, not the terms, so a quote signed for one path cannot be
    /// redeemed on the other.
    pub(crate) fn verify_terms_signature(
        provider_info: &ProviderInfo<T>,
        terms: &AgreementTermsOf<T>,
        sig: &sp_runtime::MultiSignature,
        context: &[u8],
    ) -> DispatchResult {
        let mut payload = context.to_vec();
        terms.encode_to(&mut payload);
        let hash = sp_io::hashing::blake2_256(&payload);
        ensure!(
            Self::verifies_with_key(sig, &hash, &provider_info.public_key)?,
            Error::<T>::InvalidProviderSignature
        );
        Ok(())
    }
}
