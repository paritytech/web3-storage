// SPDX-License-Identifier: Apache-2.0

//! Conversions between SDK-side substrate types (`sp_runtime`,
//! `storage_primitives`) and the generated `storage_subxt` runtime types.
//!
//! Free functions rather than `From` impls because both sides are foreign
//! types (orphan rule). `sp_core::H256` needs no conversion — it is the same
//! `primitive_types::H256` that subxt re-exports.

use storage_subxt::api::runtime_types;

use crate::agreement::AgreementTermsOf;
use runtime_types::bounded_collections::bounded_vec::BoundedVec;
use runtime_types::pallet_storage_provider::types::ChallengeId;
use runtime_types::storage_primitives as rt;

/// `sp_runtime::AccountId32` → `subxt::utils::AccountId32` (both wrap `[u8; 32]`).
pub fn to_subxt_account(a: &sp_runtime::AccountId32) -> subxt::utils::AccountId32 {
    subxt::utils::AccountId32(*AsRef::<[u8; 32]>::as_ref(a))
}

/// `subxt::utils::AccountId32` → `sp_runtime::AccountId32`.
pub fn to_sp_account(a: &subxt::utils::AccountId32) -> sp_runtime::AccountId32 {
    sp_runtime::AccountId32::new(a.0)
}

/// Render a chain-side account as the `0x…` hex string the SDK's public
/// structs carry.
pub fn account_hex(a: &subxt::utils::AccountId32) -> String {
    array_bytes::bytes2hex("0x", a.0)
}

/// Decode an account carried by a runtime-API response, where accounts arrive
/// as SCALE-encoded `Vec<u8>` rather than a typed `AccountId32`.
///
/// `AccountId32::encode()` is the bare 32 bytes, so this is a length check.
/// Returns `None` and warns on anything else — callers skip that row rather
/// than failing the whole listing, matching how `substrate::decoded_key`
/// treats an undecodable storage key.
pub fn account_from_runtime_api(bytes: &[u8], field: &str) -> Option<subxt::utils::AccountId32> {
    match <[u8; 32]>::try_from(bytes) {
        Ok(a) => Some(subxt::utils::AccountId32(a)),
        Err(_) => {
            tracing::warn!(
                "Skipping runtime API row: {field} account must be 32 bytes, got {}",
                bytes.len()
            );
            None
        }
    }
}

/// Wrap a `Vec` in the generated `BoundedVec` newtype (bounds are enforced
/// on-chain at decode time, not by this wrapper).
pub fn bounded<T>(v: Vec<T>) -> BoundedVec<T> {
    BoundedVec(v)
}

/// Unwrap a generated `BoundedVec` newtype.
pub fn unbounded<T>(v: BoundedVec<T>) -> Vec<T> {
    v.0
}

/// `sp_runtime::MultiSignature` → generated `MultiSignature`.
///
/// An explicit variant match, so a signature scheme added to either side is a
/// compile error rather than a runtime surprise.
pub fn multisig(sig: &sp_runtime::MultiSignature) -> runtime_types::sp_runtime::MultiSignature {
    use runtime_types::sp_runtime::MultiSignature as RtSig;
    match sig {
        sp_runtime::MultiSignature::Ed25519(s) => RtSig::Ed25519(s.0),
        sp_runtime::MultiSignature::Sr25519(s) => RtSig::Sr25519(s.0),
        sp_runtime::MultiSignature::Ecdsa(s) => RtSig::Ecdsa(s.0),
        sp_runtime::MultiSignature::Eth(s) => RtSig::Eth(s.0),
    }
}

/// [`storage_primitives::Commitment`] → generated twin.
pub fn commitment(c: &storage_primitives::Commitment) -> rt::Commitment {
    rt::Commitment {
        mmr_root: c.mmr_root,
        start_seq: c.start_seq,
        leaf_count: c.leaf_count,
    }
}

/// [`storage_primitives::MmrConsistencyProof`] → generated twin.
pub fn consistency_proof(
    p: &storage_primitives::MmrConsistencyProof,
) -> rt::mmr::MmrConsistencyProof {
    rt::mmr::MmrConsistencyProof {
        prev_peaks: bounded(p.prev_peaks.to_vec()),
        items: bounded(p.items.to_vec()),
    }
}

/// Generated twin → [`storage_primitives::Commitment`].
pub fn to_sp_commitment(c: &rt::Commitment) -> storage_primitives::Commitment {
    storage_primitives::Commitment {
        mmr_root: c.mmr_root,
        start_seq: c.start_seq,
        leaf_count: c.leaf_count,
    }
}

/// [`storage_primitives::ChunkLocation`] → generated twin.
pub fn chunk_location(t: &storage_primitives::ChunkLocation) -> rt::ChunkLocation {
    rt::ChunkLocation {
        leaf_index: t.leaf_index,
        chunk_index: t.chunk_index,
    }
}

/// [`storage_primitives::Role`] → generated twin.
pub fn role(r: storage_primitives::Role) -> rt::Role {
    match r {
        storage_primitives::Role::Admin => rt::Role::Admin,
        storage_primitives::Role::Writer => rt::Role::Writer,
        storage_primitives::Role::Reader => rt::Role::Reader,
    }
}

/// Generated `Role` → [`storage_primitives::Role`].
pub fn to_sp_role(r: &rt::Role) -> storage_primitives::Role {
    match r {
        rt::Role::Admin => storage_primitives::Role::Admin,
        rt::Role::Writer => storage_primitives::Role::Writer,
        rt::Role::Reader => storage_primitives::Role::Reader,
    }
}

/// [`storage_primitives::EndAction`] → generated twin.
pub fn visibility(v: storage_primitives::Visibility) -> rt::Visibility {
    match v {
        storage_primitives::Visibility::Public => rt::Visibility::Public,
        storage_primitives::Visibility::Private => rt::Visibility::Private,
    }
}

pub fn end_action(a: storage_primitives::EndAction) -> rt::EndAction {
    match a {
        storage_primitives::EndAction::Pay => rt::EndAction::Pay,
        storage_primitives::EndAction::Burn { burn_percent } => {
            rt::EndAction::Burn { burn_percent }
        }
    }
}

/// Build a generated `ChallengeId` from its parts.
pub fn challenge_id(deadline: u32, index: u16) -> ChallengeId<u32> {
    ChallengeId { deadline, index }
}

/// [`storage_primitives::MmrProof`] → generated twin.
pub fn mmr_proof(p: &storage_primitives::MmrProof) -> rt::mmr::MmrProof {
    rt::mmr::MmrProof {
        leaf: rt::mmr::MmrLeaf {
            leaf_version: p.leaf.leaf_version,
            data_root: p.leaf.data_root,
            data_size: p.leaf.data_size,
        },
        items: p.items.clone(),
    }
}

/// `storage_primitives::BucketTarget` → generated `BucketTarget`.
pub fn bucket_target(b: storage_primitives::BucketTarget) -> rt::agreement_term::BucketTarget {
    match b {
        storage_primitives::BucketTarget::New => rt::agreement_term::BucketTarget::New,
        storage_primitives::BucketTarget::Existing(id) => {
            rt::agreement_term::BucketTarget::Existing(id)
        }
    }
}

/// [`AgreementTermsOf`] → generated `AgreementTerms`.
///
/// Unlike the old dynamic encoder, this includes `ReplicaTerms::sync_price`
/// (the dynamic path silently dropped it, malforming replica agreements).
pub fn agreement_terms(
    t: &AgreementTermsOf,
) -> rt::agreement_term::AgreementTerms<subxt::utils::AccountId32, u128, u32> {
    use rt::agreement_term as at;
    at::AgreementTerms {
        owner: to_subxt_account(&t.owner),
        max_bytes: t.max_bytes,
        duration: t.duration,
        price_per_byte: t.price_per_byte,
        valid_until: t.valid_until,
        nonce: t.nonce,
        bucket: bucket_target(t.bucket),
        replica_params: t.replica_params.as_ref().map(|r| at::ReplicaTerms {
            sync_balance: r.sync_balance,
            min_sync_interval: r.min_sync_interval,
            sync_price: r.sync_price,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multisig_maps_every_variant_and_keeps_bytes() {
        use runtime_types::sp_runtime::MultiSignature as RtSig;

        let ed = [0xA1u8; 64];
        let sr = [0xB2u8; 64];
        let ecdsa = [0xC3u8; 65];
        let eth = [0xD4u8; 65];

        assert_eq!(
            multisig(&sp_runtime::MultiSignature::Ed25519(ed.into())),
            RtSig::Ed25519(ed)
        );
        assert_eq!(
            multisig(&sp_runtime::MultiSignature::Sr25519(sr.into())),
            RtSig::Sr25519(sr)
        );
        assert_eq!(
            multisig(&sp_runtime::MultiSignature::Ecdsa(ecdsa.into())),
            RtSig::Ecdsa(ecdsa)
        );
        assert_eq!(
            multisig(&sp_runtime::MultiSignature::Eth(eth.into())),
            RtSig::Eth(eth)
        );
    }

    #[test]
    fn account_round_trips() {
        let sp = sp_runtime::AccountId32::new([42u8; 32]);
        let sx = to_subxt_account(&sp);
        assert_eq!(sx.0, [42u8; 32]);
        assert_eq!(to_sp_account(&sx), sp);
    }

    #[test]
    fn account_from_runtime_api_checks_length() {
        assert_eq!(
            account_from_runtime_api(&[9u8; 32], "provider"),
            Some(subxt::utils::AccountId32([9u8; 32]))
        );
        assert_eq!(account_from_runtime_api(&[9u8; 31], "provider"), None);
        assert_eq!(account_from_runtime_api(&[9u8; 33], "provider"), None);
        assert_eq!(account_from_runtime_api(&[], "provider"), None);
    }

    #[test]
    fn agreement_terms_keeps_sync_price() {
        let terms = AgreementTermsOf {
            owner: sp_runtime::AccountId32::new([1u8; 32]),
            max_bytes: 10,
            duration: 20,
            price_per_byte: 30,
            valid_until: 40,
            nonce: 50,
            bucket: storage_primitives::BucketTarget::Existing(60),
            replica_params: Some(crate::agreement::ReplicaTermsOf {
                sync_balance: 70,
                min_sync_interval: 80,
                sync_price: 90,
            }),
        };
        let rt_terms = agreement_terms(&terms);
        assert_eq!(rt_terms.owner.0, [1u8; 32]);
        assert_eq!(rt_terms.max_bytes, 10);
        assert_eq!(
            rt_terms.bucket,
            rt::agreement_term::BucketTarget::Existing(60)
        );
        let rp = rt_terms.replica_params.expect("replica params present");
        assert_eq!(rp.sync_balance, 70);
        assert_eq!(rp.min_sync_interval, 80);
        assert_eq!(rp.sync_price, 90, "sync_price must survive the conversion");
    }

    #[test]
    fn commitment_round_trips() {
        let original = storage_primitives::Commitment {
            mmr_root: sp_core::H256::repeat_byte(0x5c),
            start_seq: 7,
            leaf_count: 3,
        };
        assert_eq!(to_sp_commitment(&commitment(&original)), original);
    }
}
