// SPDX-License-Identifier: GPL-3.0-only

//! Conversions between the generated runtime types and the provider's types.
//!
//! Nothing here calls the chain. [`crate::subxt_client`] makes the calls and
//! passes the values through these functions.

use crate::challenge_responder::DetectedChallenge;
use provider_replica::coordinator::{BucketSnapshot, ReplicaAgreementInfo};
use sp_core::crypto::{AccountId32, ExposeSecret, SecretString};
use sp_core::H256;
use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use storage_primitives::multiaddr::{multiaddr_to_http_url, MultiaddrError};
use storage_primitives::{BucketId, ChunkLocation, Commitment};
use storage_subxt::api::runtime_types::pallet_storage_provider::types::ProviderRole;
use storage_subxt::api::runtime_types::sp_runtime::MultiSignature as RuntimeMultiSignature;
use storage_subxt::api::runtime_types::storage_primitives::{
    mmr::{MmrLeaf as RuntimeMmrLeaf, MmrProof as RuntimeMmrProof},
    ChunkLocation as RuntimeChunkLocation, Commitment as RuntimeCommitment,
};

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
    /// The keypair signs as another account than the provider account. The
    /// node could not answer challenges against the provider account.
    #[error("the chain client signs as {signer}, but the provider account is {provider_account}")]
    AccountMismatch {
        /// The account of the seed's keypair.
        signer: AccountId32,
        /// The account the node runs as.
        provider_account: AccountId32,
    },
}

/// The `subxt` sr25519 keypair for a seed URI (e.g. `//Alice` or a mnemonic).
/// Fails if the keypair does not sign as `provider_account`.
pub(crate) fn subxt_keypair(
    seed: &SecretString,
    provider_account: &AccountId32,
) -> Result<subxt_signer::sr25519::Keypair, SignerSetupError> {
    let uri: subxt_signer::SecretUri = seed.expose_secret().parse()?;
    let keypair = subxt_signer::sr25519::Keypair::from_uri(&uri)?;
    let signer = AccountId32::from(keypair.public_key().0);
    if signer != *provider_account {
        return Err(SignerSetupError::AccountMismatch {
            signer,
            provider_account: provider_account.clone(),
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

/// Convert a bind address (e.g. `0.0.0.0:3333` or `[::]:3333`) to the
/// multiaddr the node advertises (e.g. `/ip4/127.0.0.1/tcp/3333`). `None`
/// when `bind_addr` is not `<host>:<port>`, when the host is not one that
/// [`multiaddr_to_http_url`] accepts, or when the port is 0: the operating
/// system then picks the port and this function does not know it.
pub(crate) fn bind_addr_to_multiaddr(bind_addr: &str) -> Option<String> {
    if let Ok(addr) = bind_addr.parse::<SocketAddr>() {
        let port = addr.port();
        if port == 0 {
            return None;
        }
        // No client can connect to the unspecified address (`0.0.0.0`, `::`).
        // Advertise loopback for it.
        return Some(match addr.ip() {
            IpAddr::V4(ip) if ip.is_unspecified() => format!("/ip4/127.0.0.1/tcp/{port}"),
            IpAddr::V4(ip) => format!("/ip4/{ip}/tcp/{port}"),
            IpAddr::V6(ip) if ip.is_unspecified() => format!("/ip6/::1/tcp/{port}"),
            IpAddr::V6(ip) => format!("/ip6/{ip}/tcp/{port}"),
        });
    }
    // A host name, e.g. `localhost:3333`.
    let (host, port) = bind_addr.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    let multiaddr = format!("/dns/{host}/tcp/{port}");
    // Other providers skip a multiaddr that does not convert.
    multiaddr_to_http_url(multiaddr.as_bytes())
        .is_ok()
        .then_some(multiaddr)
}

/// Whether [`bind_addr_to_multiaddr`] gives a loopback multiaddr for
/// `bind_addr`: the address is unspecified (`0.0.0.0`, `::`), loopback or
/// `localhost`. Only a provider on the same host can reach such a node.
pub(crate) fn advertises_loopback(bind_addr: &str) -> bool {
    match bind_addr.parse::<SocketAddr>() {
        Ok(addr) => addr.ip().is_unspecified() || addr.ip().is_loopback(),
        Err(_) => bind_addr.starts_with("localhost:"),
    }
}

/// HTTP endpoint for a provider's on-chain multiaddr. `Ok(None)` when the
/// provider registered no multiaddr, `Err` when it registered one that does
/// not convert to an HTTP URL.
pub(crate) fn provider_endpoint(multiaddr: &[u8]) -> Result<Option<String>, MultiaddrError> {
    if multiaddr.is_empty() {
        return Ok(None);
    }
    multiaddr_to_http_url(multiaddr).map(Some)
}

/// One agreement as returned by the `provider_agreements` runtime API.
type AgreementFromRuntimeApi =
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
        agreement_id: agreement.agreement_id.into(),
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

#[cfg(test)]
mod tests {
    use super::*;

    use storage_subxt::api::runtime_types::{
        pallet_storage_provider::types::ChallengeKind,
        storage_primitives::{
            AgreementId, ChunkLocation as RuntimeChunkLocation, Commitment as RuntimeCommitment,
        },
    };

    fn secret(suri: &str) -> SecretString {
        SecretString::new(suri.to_string())
    }

    /// The chain client and `ProviderState` parse the seed with different
    /// libraries; the node stops if their accounts differ.
    #[test]
    fn subxt_keypair_account_matches_provider_account() {
        let mnemonic = sp_core::crypto::DEV_PHRASE;
        let seeds = [
            "//Alice".to_string(),
            mnemonic.to_string(),
            format!("{mnemonic}//Alice"),
            format!("{mnemonic}///password"),
            format!("0x{}", "11".repeat(32)),
        ];
        for suri in seeds {
            let seed = secret(&suri);
            let account = provider_types::provider_account_from_seed(&seed).unwrap();
            assert!(subxt_keypair(&seed, &account).is_ok(), "seed {suri}");
        }
    }

    #[test]
    fn subxt_keypair_rejects_invalid_seed() {
        let alice = provider_types::provider_account_from_seed(&secret("//Alice")).unwrap();
        assert!(matches!(
            subxt_keypair(&secret("bad!seed"), &alice),
            Err(SignerSetupError::SecretUri(_))
        ));
        assert!(matches!(
            subxt_keypair(&secret("not a valid mnemonic"), &alice),
            Err(SignerSetupError::Keypair(_))
        ));
    }

    #[test]
    fn subxt_keypair_rejects_other_account() {
        let alice = provider_types::provider_account_from_seed(&secret("//Alice")).unwrap();
        assert!(matches!(
            subxt_keypair(&secret("//Bob"), &alice),
            Err(SignerSetupError::AccountMismatch { .. })
        ));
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
            agreement_id: AgreementId(0),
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
            agreement_id: AgreementId(5),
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
        let multiaddr = bind_addr_to_multiaddr("192.168.1.5:4000").unwrap();

        assert_eq!(multiaddr, "/ip4/192.168.1.5/tcp/4000");
        assert_eq!(
            provider_endpoint(multiaddr.as_bytes()),
            Ok(Some("http://192.168.1.5:4000".to_string())),
            "replicas reach this node through the multiaddr it registers"
        );
    }

    #[test]
    fn wildcard_bind_address_is_advertised_as_loopback() {
        assert_eq!(
            bind_addr_to_multiaddr("0.0.0.0:3333").as_deref(),
            Some("/ip4/127.0.0.1/tcp/3333"),
            "no client can connect to 0.0.0.0"
        );
        assert_eq!(
            bind_addr_to_multiaddr("[::]:4000").as_deref(),
            Some("/ip6/::1/tcp/4000"),
            "no client can connect to ::"
        );
        assert_eq!(
            provider_endpoint(b"/ip6/::1/tcp/4000"),
            Ok(Some("http://[::1]:4000".to_string()))
        );
    }

    #[test]
    fn unspecified_loopback_and_localhost_bind_addresses_advertise_loopback() {
        for bind_addr in [
            "0.0.0.0:3333",
            "[::]:3333",
            "127.0.0.1:3333",
            "[::1]:3333",
            "localhost:3333",
        ] {
            assert!(advertises_loopback(bind_addr), "{bind_addr}");
        }
        for bind_addr in [
            "192.168.1.5:4000",
            "[2001:db8::7]:4000",
            "provider.example:3333",
        ] {
            assert!(!advertises_loopback(bind_addr), "{bind_addr}");
        }
    }

    #[test]
    fn ipv6_bind_address_is_advertised_with_its_host_and_port() {
        let multiaddr = bind_addr_to_multiaddr("[2001:db8::7]:4000").unwrap();

        assert_eq!(multiaddr, "/ip6/2001:db8::7/tcp/4000");
        assert_eq!(
            provider_endpoint(multiaddr.as_bytes()),
            Ok(Some("http://[2001:db8::7]:4000".to_string())),
            "replicas reach this node through the multiaddr it registers"
        );
    }

    #[test]
    fn host_name_bind_address_is_advertised_as_dns() {
        let multiaddr = bind_addr_to_multiaddr("localhost:3333").unwrap();

        assert_eq!(multiaddr, "/dns/localhost/tcp/3333");
        assert_eq!(
            provider_endpoint(multiaddr.as_bytes()),
            Ok(Some("http://localhost:3333".to_string()))
        );
    }

    /// Other providers skip a multiaddr that does not convert to a URL, so
    /// the node does not register one.
    #[test]
    fn bind_host_name_that_does_not_convert_has_no_multiaddr() {
        for bind_addr in ["my host:3333", "user@host:3333", "bücher.example:3333"] {
            assert_eq!(bind_addr_to_multiaddr(bind_addr), None, "{bind_addr}");
        }
    }

    #[test]
    fn bind_address_without_a_host_and_port_has_no_multiaddr() {
        for bind_addr in [
            "",
            "3333",
            "localhost",
            ":3333",
            "localhost:http",
            "::1:3333",
            "127.0.0.1:0",
            "[::1]:0",
            "localhost:0",
        ] {
            assert_eq!(
                bind_addr_to_multiaddr(bind_addr),
                None,
                "{bind_addr:?} must not be advertised as a default address"
            );
        }
    }

    #[test]
    fn hosted_multiaddr_resolves_to_its_https_url() {
        // The example in the `--public-multiaddr` help text.
        assert_eq!(
            provider_endpoint(
                b"/dns4/example.com/tcp/443/tls/http/http-path/web3-storage-provider"
            ),
            Ok(Some(
                "https://example.com/web3-storage-provider".to_string()
            )),
            "replica sync reaches a hosted provider over TLS and under its path"
        );
    }

    #[test]
    fn multiaddr_that_does_not_convert_has_no_endpoint() {
        assert_eq!(
            provider_endpoint(b"/dns4/example.com/udp/443"),
            Err(MultiaddrError::UnsupportedTransport("udp".to_string())),
            "replica sync must not use a default URL for a multiaddr that does not convert"
        );
    }

    #[test]
    fn provider_without_a_multiaddr_has_no_endpoint() {
        assert_eq!(
            provider_endpoint(b""),
            Ok(None),
            "replica sync skips a provider that registered no address"
        );
        assert_eq!(
            provider_endpoint(b"/ip4/10.0.0.7/tcp/3333"),
            Ok(Some("http://10.0.0.7:3333".to_string()))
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
