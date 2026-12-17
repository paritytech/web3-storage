// SPDX-License-Identifier: Apache-2.0

//! The replica's signed attestation of the sync roots it holds, and the
//! trait that produces the signature over it.

use codec::Encode;
use provider_types::{ProviderSigner, SigningRefused};
use sp_core::H256;
use storage_primitives::{AgreementId, BucketId, ReplicaSyncPayload};

/// The roots array `confirm_replica_sync` takes: position 0 is the target
/// (current snapshot) root, positions 1-6 map to the bucket's prime-bucketed
/// historical slots.
pub type SyncRoots = [Option<H256>; 7];

/// A replica's signed attestation of the sync roots it claims: the roots
/// array and the signature over the [`ReplicaSyncPayload`] that contains it.
#[derive(Clone, Debug)]
pub struct SignedSyncRoots {
    /// The roots shape `confirm_replica_sync` expects: target root in
    /// position 0, positions 1–6 map to the bucket's prime-bucketed
    /// historical slots (unused by the node today).
    pub roots: SyncRoots,
    /// Scheme-tagged signature by the registered key over the SCALE-encoded
    /// [`ReplicaSyncPayload`] for `roots`.
    pub signature: sp_runtime::MultiSignature,
}

impl SignedSyncRoots {
    /// Attest the target root with the provider's registered signing key,
    /// for the replica agreement `agreement_id` of `bucket_id` on the chain
    /// with `genesis_hash`.
    pub fn sign(
        signer: &dyn SyncRootsSigner,
        genesis_hash: H256,
        bucket_id: BucketId,
        agreement_id: AgreementId,
        target_mmr_root: H256,
    ) -> Result<Self, SigningRefused> {
        let mut roots: SyncRoots = [None; 7];
        roots[0] = Some(target_mmr_root);
        let payload = ReplicaSyncPayload::new(genesis_hash, bucket_id, agreement_id, roots);
        let signature = signer.sign_sync_roots(&payload)?;
        Ok(Self { roots, signature })
    }
}

/// Signs a replica's sync-roots attestation with the provider's registered
/// key. The node owns the key material and the scheme it was registered
/// under, so it supplies the implementation; this crate only needs the
/// resulting scheme-tagged signature.
///
/// Implementations return an error while no registration is published, or
/// when the local key no longer matches the on-chain registration: the
/// pallet rejects a confirmation with a signature it cannot verify.
pub trait SyncRootsSigner: Send + Sync {
    /// Sign the SCALE encoding of `payload` with the registered key, or
    /// explain why not.
    fn sign_sync_roots(
        &self,
        payload: &ReplicaSyncPayload,
    ) -> Result<sp_runtime::MultiSignature, SigningRefused>;
}

impl SyncRootsSigner for ProviderSigner {
    fn sign_sync_roots(
        &self,
        payload: &ReplicaSyncPayload,
    ) -> Result<sp_runtime::MultiSignature, SigningRefused> {
        self.sign(&payload.encode())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sp_core::Pair;
    use sp_runtime::traits::{IdentifyAccount, Verify};
    use sp_runtime::MultiSigner;

    struct TestSigner(sp_core::sr25519::Pair);

    impl SyncRootsSigner for TestSigner {
        fn sign_sync_roots(
            &self,
            payload: &ReplicaSyncPayload,
        ) -> Result<sp_runtime::MultiSignature, SigningRefused> {
            Ok(sp_runtime::MultiSignature::Sr25519(
                self.0.sign(&payload.encode()),
            ))
        }
    }

    /// The signature `SignedSyncRoots::sign` produces must verify against the
    /// SCALE encoding of the `ReplicaSyncPayload` for the roots array it
    /// bundles: the payload the pallet reconstructs and checks in
    /// `confirm_replica_sync`.
    #[test]
    fn signed_roots_verify_against_the_replica_sync_payload() {
        let pair = sp_core::sr25519::Pair::from_string("//Test", None).unwrap();
        let account = MultiSigner::Sr25519(pair.public()).into_account();
        let signer = TestSigner(pair);
        let genesis_hash = H256::repeat_byte(1);
        let target = H256::repeat_byte(7);

        let attestation =
            SignedSyncRoots::sign(&signer, genesis_hash, 5, AgreementId(3), target).unwrap();

        assert_eq!(
            attestation.roots,
            [Some(target), None, None, None, None, None, None]
        );
        let payload = ReplicaSyncPayload::new(genesis_hash, 5, AgreementId(3), attestation.roots);
        assert!(attestation
            .signature
            .verify(payload.encode().as_slice(), &account));
    }

    fn registration(public_key: Vec<u8>) -> provider_types::ProviderInfo {
        provider_types::ProviderInfo {
            multiaddr: "/ip4/1.2.3.4/tcp/3333".to_string(),
            public_key,
            stake: 1_000,
            committed_bytes: 0,
            settings: provider_types::ProviderSettings {
                min_duration: 10,
                max_duration: 100,
                price_per_byte: 1,
                accepting_primary: true,
                replica_sync_price: None,
                accepting_extensions: true,
                max_capacity: 0,
                min_agreement_bytes: 0,
            },
            stats: Default::default(),
        }
    }

    /// The pallet verifies a sync confirmation against the registered key, so
    /// the node's signer must reject signing until the registration contains
    /// the local key, and then sign the SCALE encoding of the payload.
    #[test]
    fn provider_signer_signs_roots_only_with_the_registered_key() {
        let pair = sp_core::sr25519::Pair::from_string("//Alice", None).unwrap();
        let account = MultiSigner::Sr25519(pair.public()).into_account();
        let keypair = provider_types::ProviderKeypair::from_seed(
            &sp_core::crypto::SecretString::new("//Alice".to_string()),
            provider_types::KeyScheme::Sr25519,
        )
        .unwrap();
        let chain_state = std::sync::Arc::new(provider_types::ChainState::default());
        let signer = ProviderSigner::new(keypair, chain_state.clone());
        let payload = ReplicaSyncPayload::new(
            H256::repeat_byte(1),
            5,
            AgreementId(3),
            [
                Some(H256::repeat_byte(7)),
                None,
                None,
                None,
                None,
                None,
                None,
            ],
        );

        assert!(matches!(
            signer.sign_sync_roots(&payload),
            Err(SigningRefused::Unregistered)
        ));

        *chain_state.provider_info.write() = Some(registration(vec![1; 32]));
        assert!(matches!(
            signer.sign_sync_roots(&payload),
            Err(SigningRefused::KeyMismatch)
        ));

        *chain_state.provider_info.write() = Some(registration(signer.public_key_bytes().to_vec()));
        let signature = signer.sign_sync_roots(&payload).unwrap();
        assert!(signature.verify(payload.encode().as_slice(), &account));
    }
}
