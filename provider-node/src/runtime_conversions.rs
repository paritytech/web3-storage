// SPDX-License-Identifier: GPL-3.0-only

//! Conversions between the generated runtime types and the provider's types.
//!
//! Nothing here calls the chain. [`crate::subxt_client`] makes the calls and
//! passes the values through these functions.

use crate::challenge_responder::DetectedChallenge;
use provider_replica::coordinator::{BucketSnapshot, ReplicaAgreementInfo};
use provider_types::ChainClientError;
use sp_core::H256;
use std::collections::HashSet;
use storage_primitives::{BucketId, ChunkLocation, Commitment};
use storage_subxt::api::runtime_types::pallet_storage_provider::pallet::Call as StorageProviderCall;
use storage_subxt::api::runtime_types::pallet_storage_provider::types::ProviderRole;
use storage_subxt::api::runtime_types::sp_runtime::MultiSignature as RuntimeMultiSignature;
use storage_subxt::api::runtime_types::storage_paseo_runtime::RuntimeCall;
use storage_subxt::api::runtime_types::storage_primitives::{
    mmr::{MmrLeaf as RuntimeMmrLeaf, MmrProof as RuntimeMmrProof},
    ChunkLocation as RuntimeChunkLocation, Commitment as RuntimeCommitment,
};
use storage_subxt::api::utility::calls::ForceBatch;
use storage_subxt::api::utility::events::{ItemCompleted, ItemFailed};
use subxt::client::{ClientAtBlock, OfflineClientAtBlockT};
use subxt::error::{DispatchError, EventsError, ExtrinsicError};
use subxt::events::Event;
use subxt::metadata::ArcMetadata;
use subxt::transactions::StaticPayload;
use subxt::PolkadotConfig;

/// Convert an account from the `sp_runtime` representation the node uses into
/// the `subxt` one the generated bindings expect. Same 32 bytes either way.
pub(crate) fn subxt_account(who: &sp_runtime::AccountId32) -> subxt::utils::AccountId32 {
    subxt::utils::AccountId32(*<sp_runtime::AccountId32 as AsRef<[u8; 32]>>::as_ref(who))
}

/// An unusable `--keyfile` seed. The node stops at startup with it.
#[derive(Debug, thiserror::Error)]
pub enum SignerSetupError {
    /// The `--keyfile` contents are not a valid seed URI.
    #[error("invalid seed URI: {0}")]
    SecretUri(#[from] subxt_signer::SecretUriError),
    /// The seed parsed but no sr25519 keypair could be derived from it.
    #[error("cannot build keypair from seed: {0}")]
    Keypair(#[from] subxt_signer::sr25519::Error),
    /// The keypair signs as another account than the provider id. The node
    /// could not answer challenges against the provider id.
    #[error("the chain client signs as {signer}, but the provider id is {provider_id}")]
    AccountMismatch {
        /// The SS58 account of the seed's keypair.
        signer: String,
        /// The provider id the node runs as.
        provider_id: String,
    },
}

/// The `subxt` sr25519 keypair for a seed URI (e.g. `//Alice` or a mnemonic).
/// Fails if the keypair does not sign as `provider_id` (SS58).
pub(crate) fn subxt_keypair(
    seed: &str,
    provider_id: &str,
) -> Result<subxt_signer::sr25519::Keypair, SignerSetupError> {
    use sp_core::crypto::{AccountId32, Ss58Codec};
    let uri: subxt_signer::SecretUri = seed.parse()?;
    let keypair = subxt_signer::sr25519::Keypair::from_uri(&uri)?;
    let signer = AccountId32::from(keypair.public_key().0);
    if AccountId32::from_ss58check(provider_id).ok() != Some(signer.clone()) {
        return Err(SignerSetupError::AccountMismatch {
            signer: signer.to_ss58check(),
            provider_id: provider_id.to_string(),
        });
    }
    Ok(keypair)
}

/// `storage-primitives` and the generated bindings carry structurally identical
/// proof types; only the `H256` differs (`sp_core` vs `subxt::utils`).
pub(crate) fn to_runtime_hash(hash: H256) -> subxt::utils::H256 {
    subxt::utils::H256(hash.0)
}

pub(crate) fn to_runtime_mmr_proof(mmr_proof: storage_primitives::MmrProof) -> RuntimeMmrProof {
    RuntimeMmrProof {
        leaf: RuntimeMmrLeaf {
            leaf_version: mmr_proof.leaf.leaf_version,
            data_root: to_runtime_hash(mmr_proof.leaf.data_root),
            data_size: mmr_proof.leaf.data_size,
        },
        items: mmr_proof.items.into_iter().map(to_runtime_hash).collect(),
    }
}

fn commitment(commitment: RuntimeCommitment) -> Commitment {
    Commitment {
        mmr_root: H256::from(commitment.mmr_root.0),
        start_seq: commitment.start_seq,
        leaf_count: commitment.leaf_count,
    }
}

fn chunk_location(target: RuntimeChunkLocation) -> ChunkLocation {
    ChunkLocation {
        leaf_index: target.leaf_index,
        chunk_index: target.chunk_index,
    }
}

/// Convert a `MultiSignature` into the generated runtime type. Keeps the
/// signature scheme, which the pallet checks against the registered key.
pub(crate) fn to_runtime_signature(
    signature: &sp_runtime::MultiSignature,
) -> RuntimeMultiSignature {
    use sp_runtime::MultiSignature as MS;
    match signature {
        MS::Ed25519(s) => RuntimeMultiSignature::Ed25519(s.0),
        MS::Sr25519(s) => RuntimeMultiSignature::Sr25519(s.0),
        MS::Ecdsa(s) => RuntimeMultiSignature::Ecdsa(s.0),
        MS::Eth(s) => RuntimeMultiSignature::Eth(s.0),
    }
}

/// The generated `Challenge` value held in `StorageProvider::Challenges`.
type OnChainChallenge = storage_subxt::api::storage_provider::storage::challenges::Output;

/// Map an on-chain `Challenge` at `(deadline, index)` into the responder's
/// `DetectedChallenge`, or `None` when it targets a different provider.
pub(crate) fn detected_challenge(
    deadline: u32,
    index: u16,
    challenge: OnChainChallenge,
    our_bytes: &[u8; 32],
) -> Option<DetectedChallenge> {
    if &challenge.provider.0 != our_bytes {
        return None;
    }

    Some(DetectedChallenge {
        bucket_id: challenge.bucket_id,
        deadline,
        index,
        commitment: commitment(challenge.commitment),
        target: chunk_location(challenge.target),
    })
}

/// Snapshot for the commitment of a bucket's latest checkpoint, or the zero
/// snapshot when the bucket does not exist or has no checkpoint.
pub(crate) fn bucket_snapshot(checkpoint: Option<RuntimeCommitment>) -> BucketSnapshot {
    match checkpoint {
        Some(commitment) => BucketSnapshot {
            mmr_root: H256::from(commitment.mmr_root.0),
            leaf_count: commitment.leaf_count,
        },
        None => BucketSnapshot {
            mmr_root: H256::zero(),
            leaf_count: 0,
        },
    }
}

/// Convert a multiaddr string to an HTTP endpoint.
fn multiaddr_to_http_endpoint(multiaddr: &str) -> String {
    let parts: Vec<&str> = multiaddr.split('/').filter(|s| !s.is_empty()).collect();

    let mut host = "127.0.0.1".to_string();
    let mut port = "3333".to_string();

    let mut i = 0;
    while i < parts.len() {
        match parts[i] {
            "ip4" | "ip6" => {
                if i + 1 < parts.len() {
                    host = parts[i + 1].to_string();
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "dns4" | "dns6" | "dns" => {
                if i + 1 < parts.len() {
                    host = parts[i + 1].to_string();
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "tcp" => {
                if i + 1 < parts.len() {
                    port = parts[i + 1].to_string();
                    i += 2;
                } else {
                    i += 1;
                }
            }
            _ => {
                i += 1;
            }
        }
    }

    format!("http://{host}:{port}")
}

/// Convert a bind address (e.g. "0.0.0.0:3333") to a multiaddr string
/// (e.g. "/ip4/127.0.0.1/tcp/3333").
pub(crate) fn bind_addr_to_multiaddr(bind_addr: &str) -> String {
    let parts: Vec<&str> = bind_addr.split(':').collect();
    let (host, port) = if parts.len() == 2 {
        (parts[0], parts[1])
    } else {
        ("127.0.0.1", "3333")
    };
    // 0.0.0.0 isn't useful as a client-facing address
    let host = if host == "0.0.0.0" { "127.0.0.1" } else { host };
    format!("/ip4/{host}/tcp/{port}")
}

/// HTTP endpoint for a provider's on-chain multiaddr, or `None` when the
/// provider has none.
pub(crate) fn provider_endpoint(multiaddr: &[u8]) -> Option<String> {
    if multiaddr.is_empty() {
        return None;
    }
    Some(multiaddr_to_http_endpoint(&String::from_utf8_lossy(
        multiaddr,
    )))
}

/// One agreement as returned by the `provider_agreements` runtime API.
pub(crate) type AgreementFromRuntimeApi =
    storage_subxt::api::runtime_types::pallet_storage_provider::runtime_api::AgreementResponse;

/// Narrow a `provider_agreements` entry to the replica-sync view of it, or
/// `None` for a primary agreement — the coordinator only has duties for
/// replicas.
fn replica_agreement_info(agreement: AgreementFromRuntimeApi) -> Option<ReplicaAgreementInfo> {
    let ProviderRole::Replica {
        sync_balance,
        sync_price,
        min_sync_interval,
        last_sync,
    } = agreement.role
    else {
        return None;
    };

    Some(ReplicaAgreementInfo {
        bucket_id: agreement.bucket_id,
        sync_balance,
        sync_price,
        min_sync_interval: u64::from(min_sync_interval),
        last_sync: last_sync.map(|record| {
            (
                H256::from(record.commitment.mmr_root.0),
                u64::from(record.block),
            )
        }),
    })
}

/// One challenge as returned by the `provider_challenges` runtime API.
type ChallengeFromRuntimeApi =
    storage_subxt::api::runtime_types::pallet_storage_provider::runtime_api::ChallengeResponse;

/// Map a `provider_challenges` entry into a `DetectedChallenge`. No provider
/// check here: the runtime API filtered on-chain.
pub(crate) fn detected_from_response(challenge: ChallengeFromRuntimeApi) -> DetectedChallenge {
    DetectedChallenge {
        bucket_id: challenge.bucket_id,
        deadline: challenge.deadline,
        index: challenge.index,
        commitment: commitment(challenge.commitment),
        target: chunk_location(challenge.target),
    }
}

/// The replica agreements among `agreements` whose bucket is in
/// `local_buckets`. A bucket with no local storage has nothing to sync into.
pub(crate) fn replica_agreements_for_local_buckets(
    agreements: Vec<AgreementFromRuntimeApi>,
    local_buckets: Vec<BucketId>,
) -> Vec<ReplicaAgreementInfo> {
    let local_buckets: HashSet<BucketId> = local_buckets.into_iter().collect();
    agreements
        .into_iter()
        .filter(|agreement| local_buckets.contains(&agreement.bucket_id))
        .filter_map(replica_agreement_info)
        .collect()
}

/// Buckets of `agreements` that `claim_expired_agreement` accepts at anchor
/// block `now`: past `expires_at + settlement_timeout`.
pub(crate) fn claimable_buckets(
    agreements: Vec<AgreementFromRuntimeApi>,
    now: u32,
    settlement_timeout: u32,
) -> Vec<BucketId> {
    agreements
        .into_iter()
        .filter(|agreement| now > agreement.expires_at.saturating_add(settlement_timeout))
        .map(|agreement| agreement.bucket_id)
        .collect()
}

/// The buckets without a pending challenge. `entries` pairs each bucket with
/// its `PendingChallengesByBucket` entry. The pallet keeps an entry only
/// while the count is above zero.
pub(crate) fn buckets_without_pending_challenge<Entry>(
    entries: Vec<(BucketId, Option<Entry>)>,
) -> Vec<BucketId> {
    entries
        .into_iter()
        .filter(|(_, entry)| entry.is_none())
        .map(|(bucket_id, _)| bucket_id)
        .collect()
}

/// One `force_batch` that claims the agreement of each bucket in `buckets`.
///
/// Validates each `claim_expired_agreement` against the metadata of `at`,
/// and not the `force_batch`: the hash that validates `force_batch` covers
/// every call of the runtime, so it changes with calls the node never
/// submits. The batch encodes by name against the chain's metadata.
pub(crate) fn claim_batch<C>(
    at: &ClientAtBlock<PolkadotConfig, C>,
    buckets: &[BucketId],
) -> Result<StaticPayload<ForceBatch>, ExtrinsicError>
where
    C: OfflineClientAtBlockT<PolkadotConfig>,
{
    let transactions = at.transactions();
    let calls = buckets
        .iter()
        .map(|&bucket_id| {
            transactions.validate(
                &storage_subxt::api::tx()
                    .storage_provider()
                    .claim_expired_agreement(bucket_id),
            )?;
            Ok(RuntimeCall::StorageProvider(
                StorageProviderCall::claim_expired_agreement { bucket_id },
            ))
        })
        .collect::<Result<_, ExtrinsicError>>()?;
    Ok(storage_subxt::api::tx()
        .utility()
        .force_batch(calls)
        .unvalidated())
}

/// The buckets of `batch` whose claim the chain rejected, each with its
/// dispatch error. `events` are the events of the batch transaction:
/// `force_batch` emits one `ItemCompleted` or `ItemFailed` per call, in call
/// order.
pub(crate) fn failed_claims<'events>(
    batch: &[BucketId],
    events: impl Iterator<Item = Result<Event<'events, PolkadotConfig>, EventsError>>,
    metadata: &ArcMetadata,
) -> Result<Vec<(BucketId, String)>, ChainClientError> {
    let mut buckets = batch.iter().copied();
    let mut failures = Vec::new();
    for event in events {
        let event = event.map_err(|e| ChainClientError::decode("claim batch events", e))?;
        if event.is::<ItemCompleted>() {
            buckets.next();
        } else if event.is::<ItemFailed>() {
            if let Some(bucket_id) = buckets.next() {
                let error = DispatchError::decode_from(event.field_bytes(), metadata.clone())
                    .map_or_else(|error| error.to_string(), |error| error.to_string());
                failures.push((bucket_id, error));
            }
        }
    }
    Ok(failures)
}

#[cfg(test)]
mod tests {
    use super::*;

    use codec::Decode;
    use std::sync::Arc;
    use storage_subxt::api::runtime_types::frame_system::{EventRecord, Phase};
    use storage_subxt::api::runtime_types::pallet_utility::pallet::{
        Call as UtilityCall, Event as UtilityEvent,
    };
    use storage_subxt::api::runtime_types::sp_runtime::{
        DispatchError as RuntimeDispatchError, ModuleError,
    };
    use storage_subxt::api::runtime_types::storage_paseo_runtime::RuntimeEvent;
    use storage_subxt::api::runtime_types::{
        pallet_storage_provider::types::ChallengeKind,
        storage_primitives::{
            ChunkLocation as RuntimeChunkLocation, Commitment as RuntimeCommitment,
        },
    };
    use subxt::client::{OfflineClient, OfflineClientAtBlock};
    use subxt::config::substrate::SpecVersionForRange;
    use subxt::ext::frame_metadata::{
        v16::RuntimeMetadataV16, RuntimeMetadata, RuntimeMetadataPrefixed,
    };
    use subxt::ext::scale_decode::DecodeAsType;
    use subxt::ext::scale_encode::EncodeAsType;

    /// The chain client and `ProviderState` parse the seed with different
    /// libraries; the node stops if their accounts differ.
    #[test]
    fn subxt_keypair_account_matches_provider_id() {
        let mnemonic = sp_core::crypto::DEV_PHRASE;
        let seeds = [
            "//Alice".to_string(),
            mnemonic.to_string(),
            format!("{mnemonic}//Alice"),
            format!("{mnemonic}///password"),
            format!("0x{}", "11".repeat(32)),
        ];
        for seed in seeds {
            let provider_id = provider_http::ProviderState::provider_id_from_seed(&seed).unwrap();
            assert!(subxt_keypair(&seed, &provider_id).is_ok(), "seed {seed}");
        }
    }

    #[test]
    fn subxt_keypair_rejects_invalid_seed() {
        let alice = provider_http::ProviderState::provider_id_from_seed("//Alice").unwrap();
        assert!(matches!(
            subxt_keypair("bad!seed", &alice),
            Err(SignerSetupError::SecretUri(_))
        ));
        assert!(matches!(
            subxt_keypair("not a valid mnemonic", &alice),
            Err(SignerSetupError::Keypair(_))
        ));
    }

    #[test]
    fn subxt_keypair_rejects_other_account() {
        let alice = provider_http::ProviderState::provider_id_from_seed("//Alice").unwrap();
        for provider_id in [alice.as_str(), "not-an-account"] {
            assert!(matches!(
                subxt_keypair("//Bob", provider_id),
                Err(SignerSetupError::AccountMismatch { .. })
            ));
        }
    }

    const OURS: [u8; 32] = [9u8; 32];

    /// Build an on-chain `Challenge` targeting `provider`.
    ///
    /// Constructed from the generated type rather than from hand-rolled SCALE
    /// bytes, so a change to the runtime's `Challenge` shape breaks the build
    /// here instead of silently shifting a byte offset at runtime.
    fn on_chain_challenge(provider: [u8; 32]) -> OnChainChallenge {
        OnChainChallenge {
            bucket_id: 42,
            provider: subxt::utils::AccountId32(provider),
            challenger: subxt::utils::AccountId32([2u8; 32]),
            commitment: RuntimeCommitment {
                mmr_root: subxt::utils::H256([3u8; 32]),
                start_seq: 100,
                leaf_count: 9,
            },
            kind: ChallengeKind::Checkpoint,
            target: RuntimeChunkLocation {
                leaf_index: 7,
                chunk_index: 5,
            },
            deposit: 1_000_000_000_000,
            authorized: false,
            created_at: 1,
        }
    }

    #[test]
    fn maps_challenge_targeting_us() {
        let detected = detected_challenge(11, 3, on_chain_challenge(OURS), &OURS)
            .expect("challenge targets us");

        assert_eq!(detected.bucket_id, 42);
        assert_eq!(detected.deadline, 11);
        assert_eq!(detected.index, 3);
        assert_eq!(detected.commitment.mmr_root.0, [3u8; 32]);
        assert_eq!(detected.commitment.leaf_count, 9);
        assert_eq!(detected.commitment.start_seq, 100);
        // Both come from the nested `target: ChunkLocation`, and they are
        // deliberately different values so a swapped mapping is caught.
        assert_eq!(detected.target.leaf_index, 7);
        assert_eq!(detected.target.chunk_index, 5);
    }

    #[test]
    fn filters_challenge_targeting_another_provider() {
        assert!(
            detected_challenge(11, 3, on_chain_challenge([1u8; 32]), &OURS).is_none(),
            "challenge for another provider is filtered out"
        );
    }

    /// Build a `provider_challenges` response entry.
    fn runtime_api_challenge() -> ChallengeFromRuntimeApi {
        ChallengeFromRuntimeApi {
            bucket_id: 42,
            provider: OURS.to_vec(),
            challenger: [2u8; 32].to_vec(),
            commitment: RuntimeCommitment {
                mmr_root: subxt::utils::H256([3u8; 32]),
                start_seq: 100,
                leaf_count: 9,
            },
            target: RuntimeChunkLocation {
                leaf_index: 7,
                chunk_index: 5,
            },
            deadline: 11,
            index: 3,
            deposit: 1_000_000_000_000,
            authorized: false,
        }
    }

    #[test]
    fn maps_runtime_api_challenge() {
        let detected = detected_from_response(runtime_api_challenge());

        assert_eq!(detected.bucket_id, 42);
        assert_eq!(detected.deadline, 11);
        assert_eq!(detected.index, 3);
        assert_eq!(detected.commitment.mmr_root.0, [3u8; 32]);
        assert_eq!(detected.commitment.leaf_count, 9);
        assert_eq!(detected.commitment.start_seq, 100);
        assert_eq!(detected.target.leaf_index, 7);
        assert_eq!(detected.target.chunk_index, 5);
    }

    /// Build an agreement response carrying `role`.
    fn runtime_api_agreement(role: ProviderRole<u128, u32>) -> AgreementFromRuntimeApi {
        AgreementFromRuntimeApi {
            bucket_id: 42,
            owner: vec![1u8; 32],
            provider: OURS.to_vec(),
            max_bytes: 1024,
            payment_locked: 10,
            price_per_byte: 2,
            expires_at: 500,
            extensions_blocked: false,
            role,
            started_at: 100,
        }
    }

    #[test]
    fn agreements_are_claimable_only_after_the_settlement_window() {
        let expires_at = runtime_api_agreement(ProviderRole::Primary).expires_at;
        let claimable =
            |now| claimable_buckets(vec![runtime_api_agreement(ProviderRole::Primary)], now, 50);

        assert!(claimable(expires_at + 50).is_empty());
        assert_eq!(claimable(expires_at + 51), vec![42]);
    }

    /// The metadata that the bindings come from.
    const METADATA: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../crates/storage-subxt/metadata/storage_paseo_runtime.scale"
    ));

    /// A chain whose metadata is [`METADATA`] after `edit`.
    #[test]
    fn buckets_with_a_pending_challenge_are_filtered_out() {
        assert_eq!(
            buckets_without_pending_challenge(vec![(7, None), (9, Some(1u32)), (11, None)]),
            vec![7, 11]
        );
        assert!(buckets_without_pending_challenge(vec![(9, Some(1u32))]).is_empty());
    }

    fn chain_with_metadata(
        edit: impl FnOnce(&mut RuntimeMetadataV16),
    ) -> OfflineClientAtBlock<PolkadotConfig> {
        let mut prefixed =
            RuntimeMetadataPrefixed::decode(&mut &METADATA[..]).expect("invalid metadata");
        let RuntimeMetadata::V16(metadata) = &mut prefixed.1 else {
            panic!("metadata is not V16");
        };
        edit(metadata);
        let metadata = subxt::Metadata::try_from(prefixed).expect("edited metadata is invalid");
        let config = PolkadotConfig::builder()
            .use_historic_types(false)
            .set_metadata_for_spec_versions([(0, Arc::new(metadata))])
            .set_spec_version_for_block_ranges([SpecVersionForRange {
                block_range: 0..1,
                spec_version: 0,
                transaction_version: 0,
            }])
            .build();
        OfflineClient::new_with_config(config)
            .at_block(0u64)
            .expect("no client at block 0")
    }

    fn call_in_metadata<'a>(
        metadata: &'a mut RuntimeMetadataV16,
        pallet: &str,
        call: &str,
    ) -> &'a mut scale_info::Variant<scale_info::form::PortableForm> {
        let calls_type = metadata
            .pallets
            .iter()
            .find(|candidate| candidate.name == pallet)
            .and_then(|pallet| pallet.calls.as_ref())
            .expect("no calls in the pallet")
            .ty
            .id;
        let calls = metadata
            .types
            .types
            .iter_mut()
            .find(|candidate| candidate.id == calls_type)
            .expect("no type for the calls");
        let scale_info::TypeDef::Variant(calls) = &mut calls.ty.type_def else {
            panic!("the calls type is not an enum");
        };
        calls
            .variants
            .iter_mut()
            .find(|candidate| candidate.name == call)
            .expect("no such call")
    }

    /// A node continues to run after a runtime upgrade. An upgrade that
    /// changes a call the node never submits must not stop the claims.
    #[test]
    fn claim_batch_is_valid_after_an_unrelated_call_changes() {
        let at = chain_with_metadata(|metadata| {
            call_in_metadata(metadata, "System", "remark")
                .name
                .push_str("_v2")
        });

        let batch = claim_batch(&at, &[7, 9]).expect("claim call is not valid");
        let transactions = at.transactions();
        transactions.validate(&batch).expect("batch is not valid");
        let call_data = transactions
            .call_data(&batch)
            .expect("batch does not encode");

        let claim = |bucket_id| {
            RuntimeCall::StorageProvider(StorageProviderCall::claim_expired_agreement { bucket_id })
        };
        assert_eq!(
            RuntimeCall::decode_as_type(
                &mut &call_data[..],
                at.metadata_ref().outer_enums().call_enum_ty(),
                at.metadata_ref().types(),
            )
            .expect("call data is not a runtime call"),
            RuntimeCall::Utility(UtilityCall::force_batch {
                calls: vec![claim(7), claim(9)]
            })
        );
    }

    /// The batch as a whole is not validated, so the validation of the claim
    /// call is the only check that the chain's `claim_expired_agreement`
    /// matches the bindings.
    #[test]
    fn claim_batch_rejects_a_changed_claim_call() {
        let at = chain_with_metadata(|metadata| {
            call_in_metadata(metadata, "StorageProvider", "claim_expired_agreement").fields[0]
                .name = Some("bucket".into());
        });

        assert!(matches!(
            claim_batch(&at, &[7]),
            Err(ExtrinsicError::IncompatibleCodegen)
        ));
    }

    /// A claim that the chain rejects inside a `force_batch` does not fail
    /// the batch. The operator needs the bucket and the error to act on it.
    #[test]
    fn failed_claims_lists_each_rejected_claim_with_its_error() {
        let at = chain_with_metadata(|_| {});
        let metadata = at.metadata();
        let storage_provider = metadata
            .pallet_by_name("StorageProvider")
            .expect("no StorageProvider pallet");
        let agreement_not_expired = storage_provider
            .error_variants()
            .expect("no errors in the pallet")
            .iter()
            .find(|error| error.name == "AgreementNotExpired")
            .expect("no such error")
            .index;
        let record = |event| EventRecord {
            phase: Phase::ApplyExtrinsic(1),
            event: RuntimeEvent::Utility(event),
            topics: Vec::<subxt::utils::H256>::new(),
        };
        let records = vec![
            record(UtilityEvent::ItemCompleted),
            record(UtilityEvent::ItemFailed {
                error: RuntimeDispatchError::Module(ModuleError {
                    index: storage_provider.error_index(),
                    error: [agreement_not_expired, 0, 0, 0],
                }),
            }),
            record(UtilityEvent::ItemCompleted),
            record(UtilityEvent::BatchCompletedWithErrors),
        ];
        let records_type = metadata
            .pallet_by_name("System")
            .and_then(|system| system.storage())
            .and_then(|storage| storage.entry_by_name("Events"))
            .expect("no System::Events storage")
            .value_ty();
        let events = at.events().from_bytes(
            records
                .encode_as_type(records_type, metadata.types())
                .expect("records do not encode"),
        );

        let failures =
            failed_claims(&[7, 9, 11], events.iter(), &metadata).expect("events do not decode");

        assert_eq!(failures.len(), 1, "{failures:?}");
        let (bucket_id, error) = &failures[0];
        assert_eq!(*bucket_id, 9);
        assert!(error.contains("AgreementNotExpired"), "{error}");
    }

    #[test]
    fn primary_agreements_are_filtered_out() {
        assert!(replica_agreement_info(runtime_api_agreement(ProviderRole::Primary)).is_none());
    }

    #[test]
    fn replica_agreement_carries_its_sync_terms_and_last_sync() {
        use storage_subxt::api::runtime_types::pallet_storage_provider::types::ReplicaSyncRecord;
        use storage_subxt::api::runtime_types::storage_primitives::Commitment;

        let info = replica_agreement_info(runtime_api_agreement(ProviderRole::Replica {
            sync_balance: 700,
            sync_price: 25,
            min_sync_interval: 600,
            last_sync: Some(ReplicaSyncRecord {
                commitment: Commitment {
                    mmr_root: subxt::utils::H256([3u8; 32]),
                    // Sits between `mmr_root` and `block`, so a mapping that
                    // walked byte offsets instead of fields would read part of
                    // this back as the block number.
                    start_seq: u64::from(u32::MAX) + 1,
                    leaf_count: 9,
                },
                block: 480,
            }),
        }))
        .expect("replica role yields sync terms");

        assert_eq!(info.bucket_id, 42);
        assert_eq!(info.sync_balance, 700);
        assert_eq!(info.sync_price, 25);
        assert_eq!(info.min_sync_interval, 600);
        assert_eq!(info.last_sync, Some((H256::from([3u8; 32]), 480)));
    }

    #[test]
    fn only_locally_stored_buckets_survive_the_local_bucket_filter() {
        let replica = || ProviderRole::Replica {
            sync_balance: 700,
            sync_price: 25,
            min_sync_interval: 600,
            last_sync: None,
        };
        let agreement_for = |bucket_id| AgreementFromRuntimeApi {
            bucket_id,
            ..runtime_api_agreement(replica())
        };

        let from_chain = vec![agreement_for(42), agreement_for(43), agreement_for(44)];

        let kept: Vec<BucketId> = replica_agreements_for_local_buckets(from_chain, vec![42, 44])
            .into_iter()
            .map(|info| info.bucket_id)
            .collect();

        assert_eq!(kept, vec![42, 44]);
    }

    #[test]
    fn replica_agreement_without_a_sync_yet_has_no_last_sync() {
        let info = replica_agreement_info(runtime_api_agreement(ProviderRole::Replica {
            sync_balance: 0,
            sync_price: 1,
            min_sync_interval: 10,
            last_sync: None,
        }))
        .expect("replica role yields sync terms");

        assert!(info.last_sync.is_none());
    }

    #[test]
    fn advertised_multiaddr_resolves_to_the_bind_address() {
        let multiaddr = bind_addr_to_multiaddr("192.168.1.5:4000");

        assert_eq!(multiaddr, "/ip4/192.168.1.5/tcp/4000");
        assert_eq!(
            multiaddr_to_http_endpoint(&multiaddr),
            "http://192.168.1.5:4000",
            "replicas reach this node through the multiaddr it registers"
        );
    }

    #[test]
    fn wildcard_bind_address_is_advertised_as_loopback() {
        assert_eq!(
            bind_addr_to_multiaddr("0.0.0.0:3333"),
            "/ip4/127.0.0.1/tcp/3333",
            "no client can connect to 0.0.0.0"
        );
    }

    #[test]
    fn dns_multiaddr_resolves_to_its_host_and_port() {
        assert_eq!(
            multiaddr_to_http_endpoint("/dns4/provider.example/tcp/8080"),
            "http://provider.example:8080",
            "a provider can register a DNS name instead of an IP address"
        );
    }

    #[test]
    fn provider_without_a_multiaddr_has_no_endpoint() {
        assert_eq!(
            provider_endpoint(b""),
            None,
            "replica sync skips a provider that registered no address"
        );
        assert_eq!(
            provider_endpoint(b"/ip4/10.0.0.7/tcp/3333"),
            Some("http://10.0.0.7:3333".to_string())
        );
    }

    #[test]
    fn bucket_snapshot_takes_root_and_leaf_count_from_the_checkpoint() {
        let snapshot = bucket_snapshot(Some(RuntimeCommitment {
            mmr_root: subxt::utils::H256([3u8; 32]),
            start_seq: 100,
            leaf_count: 9,
        }));

        assert_eq!(snapshot.mmr_root, H256::from([3u8; 32]));
        assert_eq!(
            snapshot.leaf_count, 9,
            "replica sync compares its local leaf count with this value"
        );
    }

    #[test]
    fn bucket_without_a_checkpoint_has_the_zero_snapshot() {
        let snapshot = bucket_snapshot(None);

        assert_eq!(snapshot.mmr_root, H256::zero());
        assert_eq!(
            snapshot.leaf_count, 0,
            "a bucket with no checkpoint has no leaves to sync"
        );
    }

    #[test]
    fn signature_keeps_its_scheme_and_bytes() {
        let sr25519 =
            sp_runtime::MultiSignature::Sr25519(sp_core::sr25519::Signature::from_raw([7u8; 64]));
        let ed25519 =
            sp_runtime::MultiSignature::Ed25519(sp_core::ed25519::Signature::from_raw([8u8; 64]));

        assert_eq!(
            to_runtime_signature(&sr25519),
            RuntimeMultiSignature::Sr25519([7u8; 64]),
            "the pallet verifies the signature with the scheme of the registered key"
        );
        assert_eq!(
            to_runtime_signature(&ed25519),
            RuntimeMultiSignature::Ed25519([8u8; 64])
        );

        let ecdsa =
            sp_runtime::MultiSignature::Ecdsa(sp_core::ecdsa::Signature::from_raw([9u8; 65]));
        let eth =
            sp_runtime::MultiSignature::Eth(sp_core::ecdsa::KeccakSignature::from_raw([10u8; 65]));

        assert_eq!(
            to_runtime_signature(&ecdsa),
            RuntimeMultiSignature::Ecdsa([9u8; 65])
        );
        assert_eq!(
            to_runtime_signature(&eth),
            RuntimeMultiSignature::Eth([10u8; 65])
        );
    }

    #[test]
    fn mmr_proof_keeps_every_field() {
        let runtime_proof = to_runtime_mmr_proof(storage_primitives::MmrProof {
            leaf: storage_primitives::MmrLeaf {
                leaf_version: 1,
                data_root: H256::repeat_byte(2),
                data_size: 3,
            },
            items: vec![H256::repeat_byte(5), H256::repeat_byte(6)],
        });

        assert_eq!(
            runtime_proof,
            RuntimeMmrProof {
                leaf: RuntimeMmrLeaf {
                    leaf_version: 1,
                    data_root: subxt::utils::H256([2u8; 32]),
                    data_size: 3,
                },
                items: vec![
                    subxt::utils::H256([5u8; 32]),
                    subxt::utils::H256([6u8; 32])
                ],
            },
            "the pallet recomputes the MMR root from these fields, so a swapped field fails the challenge response"
        );
    }
}
