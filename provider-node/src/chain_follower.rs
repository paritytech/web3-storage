// SPDX-License-Identifier: GPL-3.0-only

//! Subxt implementation of the chain-state coordinator's chain interface
//! ([`ChainFollower`], [`FinalizedBlocks`], [`ChainStateChainClient`]).
//!
//! [`SubxtChainFollower`] owns the node's chain connection and publishes each
//! new connection to the other chain consumers through a watch channel.

use crate::chain_connection::{self, ChainHandle, ChainTransport};
use crate::event_decoding::decode_block_events;
use crate::runtime_conversions::subxt_account;
use crate::subxt_client::{fetch_current_anchor_block, fetch_provider_info};
use provider_coordinator::{
    ChainConnection, ChainFollower, ChainStateChainClient, FinalizedBlock, FinalizedBlocks,
};
use provider_types::{ChainClientError, ProviderInfo, ProviderSettings, ProviderStats};
use sp_core::H256;
use sp_runtime::AccountId32;
use std::time::Duration;
use storage_subxt::api::runtime_types::pallet_storage_provider::runtime_api::ProviderInfoResponse;
use subxt::{OnlineClient, PolkadotConfig};
use tokio::sync::watch;

/// Convert the `provider_info` runtime API response into the node's view of
/// it, resolving the response's byte vectors into `String`/`Vec<u8>`.
///
/// A free function rather than a `From` impl: both types are foreign here
/// (`ProviderInfoResponse` comes from `storage-subxt`'s generated bindings,
/// `ProviderInfo` from `provider-types`), so the orphan rule rules out the
/// trait impl.
fn provider_info_from_runtime(info: ProviderInfoResponse) -> ProviderInfo {
    ProviderInfo {
        multiaddr: String::from_utf8_lossy(&info.multiaddr).into_owned(),
        public_key: info.public_key,
        stake: info.stake,
        committed_bytes: info.committed_bytes,
        settings: ProviderSettings {
            min_duration: info.min_duration,
            max_duration: info.max_duration,
            price_per_byte: info.price_per_byte,
            accepting_primary: info.accepting_primary,
            replica_sync_price: info.replica_sync_price,
            accepting_extensions: info.accepting_extensions,
            max_capacity: info.max_capacity,
            min_agreement_bytes: info.min_agreement_bytes,
        },
        stats: ProviderStats {
            registered_at: info.stats.registered_at,
            agreements_total: info.stats.agreements_total,
            agreements_extended: info.stats.agreements_extended,
            agreements_not_extended: info.stats.agreements_not_extended,
            agreements_burned: info.stats.agreements_burned,
            total_bytes_committed: info.stats.total_bytes_committed,
            challenges_received_authorized: info.stats.challenges_received_authorized,
            challenges_received_public: info.stats.challenges_received_public,
            challenges_failed: info.stats.challenges_failed,
        },
    }
}

// ── chain reads ───────────────────────────────────────────────────────────────

/// Production [`ChainStateChainClient`] running typed runtime API calls and
/// constant reads —
/// through the generated `storage-subxt` bindings — on the coordinator's own
/// subxt connection (shared with the block subscription).
struct SubxtChainStateClient {
    api: OnlineClient<PolkadotConfig>,
}

#[async_trait::async_trait]
impl ChainStateChainClient for SubxtChainStateClient {
    async fn get_provider_info(
        &self,
        who: &AccountId32,
    ) -> Result<Option<ProviderInfo>, ChainClientError> {
        let at = self
            .api
            .at_current_block()
            .await
            .map_err(|e| ChainClientError::query("current block", e))?;
        let info = fetch_provider_info(&at, subxt_account(who)).await?;
        Ok(info.map(provider_info_from_runtime))
    }

    async fn fetch_request_timeout(&self) -> Result<Option<u32>, ChainClientError> {
        let at = self
            .api
            .at_current_block()
            .await
            .map_err(|e| ChainClientError::query("current block", e))?;

        // `unvalidated`: see the `storage-subxt` crate docs.
        match at.constants().entry(
            storage_subxt::api::constants()
                .storage_provider()
                .request_timeout()
                .unvalidated(),
        ) {
            Ok(timeout) => Ok(Some(timeout)),
            // A runtime without the constant is a different thing from a failed
            // read: the caller logs it as a metadata gap and leaves the pallet
            // constants unset, rather than treating it as a chain error.
            Err(
                subxt::error::ConstantError::PalletNameNotFound(_)
                | subxt::error::ConstantError::ConstantNameNotFound { .. },
            ) => Ok(None),
            // The constant comes from the local metadata copy, so every other
            // failure is a metadata or decode mismatch.
            Err(e) => Err(ChainClientError::decode("RequestTimeout", e)),
        }
    }
}

// ── chain follower ───────────────────────────────────────────────────────────

/// [`ChainFollower`] over a subxt connection to `transport`. Publishes each
/// new connection through `chain_tx`.
pub(crate) struct SubxtChainFollower {
    transport: ChainTransport,
    /// Time limit for each connect.
    connect_timeout: Duration,
    chain_tx: watch::Sender<Option<ChainHandle>>,
    /// Genesis hash of the chain the store is bound to.
    genesis_hash: H256,
}

impl SubxtChainFollower {
    pub(crate) fn new(
        transport: ChainTransport,
        connect_timeout: Duration,
        chain_tx: watch::Sender<Option<ChainHandle>>,
        genesis_hash: H256,
    ) -> Self {
        Self {
            transport,
            connect_timeout,
            chain_tx,
            genesis_hash,
        }
    }

    /// Check that `handle` is on the bound chain, start its block stream, and
    /// publish it.
    async fn accept(&self, handle: ChainHandle) -> Result<ChainConnection, ChainClientError> {
        let api = handle.api.clone();
        let connected = H256(api.genesis_hash().0);
        if connected != self.genesis_hash {
            return Err(ChainClientError::ChainMismatch {
                expected: self.genesis_hash,
                connected,
            });
        }
        let blocks = api
            .stream_blocks()
            .await
            .map_err(|e| ChainClientError::query("finalized block subscription", e))?;

        // Publish the new connection only after the block stream is up, so
        // consumers never observe a handle whose backend failed immediately.
        self.chain_tx.send_replace(Some(handle));

        Ok(ChainConnection {
            blocks: Box::new(SubxtFinalizedBlocks { blocks }),
            client: Box::new(SubxtChainStateClient { api }),
        })
    }
}

#[async_trait::async_trait]
impl ChainFollower for SubxtChainFollower {
    /// One time limit covers building the connection and subscribing to its
    /// finalized blocks.
    async fn connect(&self) -> Result<ChainConnection, ChainClientError> {
        let timeout = self.connect_timeout;
        tokio::time::timeout(timeout, async {
            let handle = chain_connection::open(&self.transport)
                .await
                .map_err(|e| ChainClientError::query("chain connection", e))?;
            self.accept(handle).await
        })
        .await
        .map_err(|_| {
            ChainClientError::query(
                "chain connection",
                chain_connection::Error::Timeout(timeout.as_secs()),
            )
        })?
    }
}

struct SubxtFinalizedBlocks {
    blocks: subxt::client::Blocks<PolkadotConfig>,
}

#[async_trait::async_trait]
impl FinalizedBlocks for SubxtFinalizedBlocks {
    async fn next(&mut self) -> Option<FinalizedBlock> {
        let block = match self.blocks.next().await {
            Some(Ok(block)) => block,
            Some(Err(e)) => {
                tracing::warn!("chain-state coordinator: block subscription error: {e}");
                return None;
            }
            None => return None,
        };
        let number = block.number() as u32;

        tracing::debug!("Finalized block: {}", number);

        // One block-scoped handle drives both reads below.
        let at = match block.at().await {
            Ok(at) => at,
            Err(e) => {
                tracing::warn!(
                    "chain-state coordinator: failed to get block handle for {number}: {e}"
                );
                return Some(FinalizedBlock {
                    number,
                    anchor_block: None,
                    events: None,
                });
            }
        };

        // Track the pallet's anchor block (the clock all on-chain durations
        // are measured against) at this finalized block, via its runtime
        // API — so the provider never needs to know which block notion the
        // pallet uses. A failed read keeps the coordinator's previous value.
        let anchor_block = match fetch_current_anchor_block(&at).await {
            Ok(anchor_block) => Some(anchor_block),
            Err(e) => {
                tracing::warn!(
                    "chain-state coordinator: failed to fetch anchor block for block \
                     {number}: {e}; keeping previous value"
                );
                None
            }
        };

        let events = match at.events().fetch().await {
            Ok(events) => decode_block_events(&events, number),
            Err(e) => {
                tracing::warn!(
                    "chain-state coordinator: failed to fetch events for block {number}: {e}"
                );
                None
            }
        };

        Some(FinalizedBlock {
            number,
            anchor_block,
            events,
        })
    }
}

// ── tests ─────────────────────────────────────────────────────────────────────
//
// These run the subxt decode paths through a real `OnlineClient` over canned
// RPC responses and the tracked runtime metadata snapshot, with values encoded
// against the actual runtime types. A runtime upgrade that renames or reshapes
// a field these read fails here. `provider-coordinator` tests its own loop
// against a mock `ChainFollower`.
#[cfg(test)]
mod tests {
    use super::*;
    use provider_events::BlockEvent;
    use std::sync::Arc;
    use subxt::backend::LegacyBackend;
    use subxt::ext::scale_encode::EncodeAsType;
    use subxt::ext::scale_value::Value;
    use subxt_rpcs::client::mock_rpc_client::Json;
    use subxt_rpcs::client::{MockRpcClient, RpcClient};

    /// Pallet whose storage, constants, and events these tests exercise.
    const PALLET_NAME: &str = "StorageProvider";

    /// Tracked runtime metadata snapshot (shared with the PAPI codegen).
    const METADATA: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../packages/papi/.papi/metadata/parachain.scale"
    ));
    const BLOCK_HASH: &str = "0x2222222222222222222222222222222222222222222222222222222222222222";
    const GENESIS_HASH: &str = "0x1111111111111111111111111111111111111111111111111111111111111111";

    fn metadata() -> subxt::Metadata {
        use codec::Decode;
        subxt::Metadata::decode(&mut &METADATA[..]).expect("tracked metadata decodes")
    }

    fn provider_account() -> AccountId32 {
        AccountId32::new([7u8; 32])
    }

    /// `0x`-prefixed twox128(pallet) ++ twox128(entry) storage-key prefix.
    fn key_prefix(pallet: &str, entry: &str) -> String {
        let mut key = sp_crypto_hashing::twox_128(pallet.as_bytes()).to_vec();
        key.extend(sp_crypto_hashing::twox_128(entry.as_bytes()));
        array_bytes::bytes2hex("0x", &key)
    }

    /// Look up the value type of a storage entry in the runtime metadata.
    fn storage_value_type(md: &subxt::Metadata, pallet: &str, entry: &str) -> u32 {
        md.pallet_by_name(pallet)
            .expect("pallet in metadata")
            .storage()
            .expect("pallet has storage")
            .entry_by_name(entry)
            .expect("entry in metadata")
            .value_ty()
    }

    /// SCALE-encode a value as the given runtime type.
    fn encode_value<V: EncodeAsType>(md: &subxt::Metadata, ty: u32, value: &V) -> Vec<u8> {
        let mut out = Vec::new();
        value
            .encode_as_type_to(ty, md.types(), &mut out)
            .expect("value encodes as type");
        out
    }

    /// A `provider_info` runtime API answer built from the generated runtime
    /// type, so a field added to `ProviderInfoResponse` fails to compile here
    /// instead of failing to encode at test time.
    fn provider_info_response(replica_sync_price: Option<u128>) -> ProviderInfoResponse {
        use storage_subxt::api::runtime_types::pallet_storage_provider::runtime_api::ProviderStatsInfo;
        ProviderInfoResponse {
            multiaddr: b"/ip4/1.2.3.4/tcp/3333".to_vec(),
            public_key: vec![9u8; 32],
            stake: 1_000,
            committed_bytes: 500,
            min_duration: 10,
            max_duration: 100,
            price_per_byte: 5,
            accepting_primary: true,
            replica_sync_price,
            accepting_extensions: true,
            max_capacity: 10_000,
            min_agreement_bytes: 0,
            available_capacity: Some(9_500),
            stats: ProviderStatsInfo {
                registered_at: 1,
                agreements_total: 3,
                agreements_extended: 0,
                agreements_not_extended: 0,
                agreements_burned: 0,
                amount_burned: 0,
                total_bytes_committed: 500,
                challenges_received_authorized: 2,
                challenges_received_public: 0,
                challenges_failed: 1,
                lifetime_revenue: 0,
                reputation: 100,
            },
        }
    }

    /// SCALE bytes of the `provider_info` runtime API's `Option` answer, encoded
    /// against the output type in the tracked metadata.
    fn encoded_provider_info_answer(
        md: &subxt::Metadata,
        info: Option<ProviderInfoResponse>,
    ) -> Vec<u8> {
        let ty = md
            .runtime_api_trait_by_name("StorageProviderApi")
            .expect("runtime API in metadata")
            .method_by_name("provider_info")
            .expect("method in metadata")
            .output_ty();
        encode_value(md, ty, &info)
    }

    /// Wrap a `StorageProvider` event value in an `EventRecord`.
    fn event_record(event: Value) -> Value {
        Value::named_composite([
            ("phase", Value::unnamed_variant("Initialization", vec![])),
            (
                "event",
                Value::unnamed_variant("StorageProvider", vec![event]),
            ),
            ("topics", Value::unnamed_composite(Vec::<Value>::new())),
        ])
    }

    /// `System::Events` bytes holding a `ProviderRegistered` (exercising the
    /// provider-lifecycle decoding) and a `ChallengeCreated` (exercising the fan-out
    /// decoding) for `provider`, encoded against the real runtime types.
    fn encoded_events(md: &subxt::Metadata, provider: &AccountId32) -> Vec<u8> {
        let provider_bytes = <AccountId32 as AsRef<[u8]>>::as_ref(provider);
        let registered = event_record(Value::named_variant(
            "ProviderRegistered",
            [
                ("provider", Value::from_bytes(provider_bytes)),
                ("stake", Value::u128(1_000)),
            ],
        ));
        let challenge_created = event_record(Value::named_variant(
            "ChallengeCreated",
            [
                (
                    "challenge_id",
                    Value::named_composite([
                        ("deadline", Value::u128(777)),
                        ("index", Value::u128(3)),
                    ]),
                ),
                ("bucket_id", Value::u128(9)),
                ("provider", Value::from_bytes(provider_bytes)),
                ("challenger", Value::from_bytes([8u8; 32])),
                ("respond_by", Value::u128(777)),
            ],
        ));
        let ty = storage_value_type(md, "System", "Events");
        encode_value(
            md,
            ty,
            &Value::unnamed_composite([registered, challenge_created]),
        )
    }

    /// `System::Events` bytes holding one of each membership-changing event
    /// (buckets 7, 7, 8, and 9) plus a `ProviderRegistered` that carries no
    /// bucket at all, encoded against the real runtime types.
    fn encoded_membership_events(md: &subxt::Metadata, provider: &AccountId32) -> Vec<u8> {
        let member = Value::from_bytes([3u8; 32]);
        let bucket_created = event_record(Value::named_variant(
            "BucketCreated",
            [
                ("bucket_id", Value::u128(9)),
                ("admin", Value::from_bytes([4u8; 32])),
            ],
        ));
        let member_set = event_record(Value::named_variant(
            "MemberSet",
            [
                ("bucket_id", Value::u128(7)),
                ("member", member.clone()),
                (
                    "role",
                    Value::unnamed_variant("Writer", Vec::<Value>::new()),
                ),
            ],
        ));
        let member_removed = event_record(Value::named_variant(
            "MemberRemoved",
            [("bucket_id", Value::u128(7)), ("member", member)],
        ));
        let bucket_deleted = event_record(Value::named_variant(
            "BucketDeleted",
            [("bucket_id", Value::u128(8))],
        ));
        let registered = event_record(Value::named_variant(
            "ProviderRegistered",
            [
                (
                    "provider",
                    Value::from_bytes(<AccountId32 as AsRef<[u8]>>::as_ref(provider)),
                ),
                ("stake", Value::u128(1_000)),
            ],
        ));
        let ty = storage_value_type(md, "System", "Events");
        encode_value(
            md,
            ty,
            &Value::unnamed_composite([
                bucket_created,
                member_set,
                member_removed,
                bucket_deleted,
                registered,
            ]),
        )
    }

    /// The `BucketMembershipChanged` bucket ids [`decode_block_events`]
    /// produces from `events`, in encounter order.
    fn membership_changed_bucket_ids(events: &subxt::events::Events<PolkadotConfig>) -> Vec<u64> {
        decode_block_events(events, 0)
            .expect("events decode")
            .into_iter()
            .filter_map(|event| match event {
                BlockEvent::BucketMembershipChanged { bucket_id } => Some(bucket_id),
                _ => None,
            })
            .collect()
    }

    fn header_json(number: u32) -> serde_json::Value {
        serde_json::json!({
            "parentHash": GENESIS_HASH,
            "number": format!("{number:#x}"),
            "stateRoot": GENESIS_HASH,
            "extrinsicsRoot": GENESIS_HASH,
            "digest": { "logs": [] }
        })
    }

    fn runtime_version_json() -> serde_json::Value {
        serde_json::json!({
            "specName": "test",
            "implName": "test",
            "authoringVersion": 1,
            "specVersion": 1,
            "implVersion": 1,
            "apis": [],
            "transactionVersion": 1,
            "stateVersion": 1
        })
    }

    /// Build a real `OnlineClient` over a mock RPC connection.
    ///
    /// `storage` maps a storage-key prefix (see [`key_prefix`]) to the hex
    /// value served for reads under it; unmapped keys read as absent. Every
    /// mocked header carries block number 42; the runtime API always answers
    /// `4242` for the anchor block, so a test can tell the two apart.
    async fn mock_api(storage: Vec<(String, String)>) -> subxt::OnlineClient<PolkadotConfig> {
        mock_api_with_metadata(METADATA.to_vec(), storage).await
    }

    /// [`mock_api`] whose `provider_info` runtime API answers with `answer`,
    /// SCALE bytes of the `Option` it returns.
    async fn mock_api_with_provider_info(answer: Vec<u8>) -> subxt::OnlineClient<PolkadotConfig> {
        build_mock_api(METADATA.to_vec(), vec![], answer).await
    }

    /// [`mock_api`] serving `metadata` instead of the tracked snapshot.
    async fn mock_api_with_metadata(
        metadata: Vec<u8>,
        storage: Vec<(String, String)>,
    ) -> subxt::OnlineClient<PolkadotConfig> {
        // `None`: no provider is registered.
        build_mock_api(metadata, storage, vec![0]).await
    }

    async fn build_mock_api(
        metadata: Vec<u8>,
        storage: Vec<(String, String)>,
        provider_info_answer: Vec<u8>,
    ) -> subxt::OnlineClient<PolkadotConfig> {
        let metadata_hex = array_bytes::bytes2hex("0x", &metadata);
        let metadata = Arc::new(metadata);
        let mock = MockRpcClient::builder()
            .method_handler("state_getMetadata", move |_params| {
                let metadata_hex = metadata_hex.clone();
                async move { Json(metadata_hex) }
            })
            .method_handler("state_call", move |params| {
                let metadata = Arc::clone(&metadata);
                let provider_info_answer = provider_info_answer.clone();
                async move {
                    use codec::Encode;
                    let raw = params.map(|p| p.get().to_string()).unwrap_or_default();
                    let function: String = serde_json::from_str::<Vec<serde_json::Value>>(&raw)
                        .ok()
                        .and_then(|p| p.first().and_then(|f| f.as_str().map(str::to_string)))
                        .unwrap_or_default();
                    let response = match function.as_str() {
                        // The runtime metadata version(s) this "node" serves:
                        // exactly the tracked snapshot's version.
                        "Metadata_metadata_versions" => vec![u32::from(metadata[4])].encode(),
                        "Metadata_metadata_at_version" => Some(metadata.to_vec()).encode(),
                        "Metadata_metadata" => metadata.to_vec().encode(),
                        // Anchor block the follower reads per finalized block.
                        // Deliberately distinct from the mocked header number (42)
                        // so a test fails if a decode ever regresses to reading
                        // the parachain height instead of the runtime API.
                        "StorageProviderApi_current_anchor_block" => 4242u32.encode(),
                        "StorageProviderApi_provider_info" => provider_info_answer,
                        // sp_version::RuntimeVersion, field by field.
                        "Core_version" => (
                            "test".to_string(),           // spec_name
                            "test".to_string(),           // impl_name
                            1u32,                         // authoring_version
                            1u32,                         // spec_version
                            1u32,                         // impl_version
                            Vec::<([u8; 8], u32)>::new(), // apis
                            1u32,                         // transaction_version
                            1u8,                          // system_version
                        )
                            .encode(),
                        other => panic!("mock RPC: unhandled state_call {other}"),
                    };
                    Json(array_bytes::bytes2hex("0x", &response))
                }
            })
            .method_handler("chain_getBlockHash", |_params| async {
                Json(GENESIS_HASH.to_string())
            })
            .method_handler("chain_getFinalizedHead", |_params| async {
                Json(BLOCK_HASH.to_string())
            })
            .method_handler("chain_getHeader", |_params| async { Json(header_json(42)) })
            .method_handler("state_getRuntimeVersion", |_params| async {
                Json(runtime_version_json())
            })
            .method_handler("state_getStorage", move |params| {
                let storage = storage.clone();
                async move {
                    let key: String = params
                        .map(|p| {
                            let (key, _rest): (String, serde_json::Value) =
                                serde_json::from_str(p.get())
                                    .or_else(|_| {
                                        serde_json::from_str::<(String,)>(p.get())
                                            .map(|(k,)| (k, serde_json::Value::Null))
                                    })
                                    .expect("storage params decode");
                            key
                        })
                        .unwrap_or_default();
                    let value = storage
                        .iter()
                        .find(|(prefix, _)| key.starts_with(prefix.as_str()))
                        .map(|(_, value)| value.clone());
                    Json(value)
                }
            })
            .subscription_handler("chain_subscribeFinalizedHeads", |_params, _unsub| async {
                vec![Json(header_json(42))]
            })
            .subscription_handler("state_subscribeRuntimeVersion", |_params, _unsub| async {
                vec![Json(runtime_version_json())]
            })
            .method_fallback(|name, _params| async move {
                panic!("mock RPC: unhandled method {name}");
                #[allow(unreachable_code)]
                Json(serde_json::Value::Null)
            })
            .subscription_fallback(|name, _params, _unsub| async move {
                panic!("mock RPC: unhandled subscription {name}");
                #[allow(unreachable_code)]
                Vec::<Json<serde_json::Value>>::new()
            })
            .build();

        let backend = LegacyBackend::builder().build(RpcClient::new(mock));
        subxt::OnlineClient::<PolkadotConfig>::from_backend(Arc::new(backend))
            .await
            .expect("client over mock RPC")
    }

    #[tokio::test]
    async fn request_timeout_constant_reads_from_real_metadata() {
        let md = metadata();
        let client = SubxtChainStateClient {
            api: mock_api(vec![]).await,
        };

        let timeout = client
            .fetch_request_timeout()
            .await
            .expect("constant fetch succeeds")
            .expect("RequestTimeout present in metadata");

        // Self-consistency: the dynamic lookup must agree with the raw
        // constant bytes in the same metadata.
        let expected = {
            use codec::Decode;
            let constant = md
                .pallet_by_name(PALLET_NAME)
                .expect("pallet in metadata")
                .constant_by_name("RequestTimeout")
                .expect("constant in metadata");
            u32::decode(&mut constant.value()).expect("u32 constant")
        };
        assert_eq!(timeout, expected);
    }

    #[tokio::test]
    async fn provider_info_absent_reads_as_none() {
        let md = metadata();
        let client = SubxtChainStateClient {
            api: mock_api_with_provider_info(encoded_provider_info_answer(&md, None)).await,
        };
        let info = client
            .get_provider_info(&provider_account())
            .await
            .expect("runtime API call succeeds");
        assert!(info.is_none());
    }

    /// An answer whose bytes don't match the runtime type must error, not
    /// decode to a half-populated `ProviderInfo`. The dynamic decoder the node
    /// once used silently defaulted `multiaddr`, `replica_sync_price` and the
    /// two stats counters on a field miss, which let a runtime mismatch
    /// degrade quietly.
    #[tokio::test]
    async fn provider_info_decode_failure_is_an_error() {
        // `Some` tag followed by too few bytes for the response struct.
        let client = SubxtChainStateClient {
            api: mock_api_with_provider_info(vec![1, 0]).await,
        };
        let err = client
            .get_provider_info(&provider_account())
            .await
            .expect_err("malformed provider_info bytes must not decode");
        assert!(
            matches!(
                err,
                ChainClientError::Query {
                    what: "provider info",
                    ..
                }
            ),
            "unexpected error: {err:?}"
        );
    }

    #[tokio::test]
    async fn provider_info_round_trips_through_runtime_types() {
        let md = metadata();
        let encoded = encoded_provider_info_answer(&md, Some(provider_info_response(Some(7))));
        let client = SubxtChainStateClient {
            api: mock_api_with_provider_info(encoded).await,
        };

        let info = client
            .get_provider_info(&provider_account())
            .await
            .expect("runtime API call succeeds")
            .expect("provider info decodes");
        assert_eq!(info.multiaddr, "/ip4/1.2.3.4/tcp/3333");
        assert_eq!(info.public_key, vec![9u8; 32]);
        assert_eq!(info.stake, 1_000);
        assert_eq!(info.committed_bytes, 500);
        assert_eq!(info.settings.min_duration, 10);
        assert_eq!(info.settings.max_duration, 100);
        assert_eq!(info.settings.price_per_byte, 5);
        assert!(info.settings.accepting_primary);
        assert!(info.settings.accepting_extensions);
        assert_eq!(info.settings.max_capacity, 10_000);
        assert_eq!(info.settings.replica_sync_price, Some(7));
        // Every `stats` counter is carried across, not just the two the node
        // reads today - a dropped field here is a silent zero.
        assert_eq!(info.stats.registered_at, 1);
        assert_eq!(info.stats.agreements_total, 3);
        assert_eq!(info.stats.total_bytes_committed, 500);
        assert_eq!(info.stats.challenges_received_authorized, 2);
        assert_eq!(info.stats.challenges_failed, 1);
    }

    /// A `SubxtChainClient` over the mocked chain connection, signing as
    /// `//Alice`.
    fn chain_client_over(
        api: subxt::OnlineClient<PolkadotConfig>,
    ) -> crate::subxt_client::SubxtChainClient {
        let seed = sp_core::crypto::SecretString::new("//Alice".to_string());
        let account =
            provider_types::provider_account_from_seed(&seed).expect("//Alice is a valid seed");
        let (_tx, rx) = watch::channel(Some(ChainHandle::from_api(api)));
        crate::subxt_client::SubxtChainClient::new(rx, &seed, &account)
            .expect("//Alice signs as its own account")
    }

    /// Replica sync resolves a peer's HTTP endpoint from the multiaddr in its
    /// `provider_info` answer, and skips a peer with no registration.
    #[tokio::test]
    async fn peer_endpoints_come_from_provider_info() {
        let md = metadata();
        let peer = subxt::utils::AccountId32([3u8; 32]);

        let registered = chain_client_over(
            mock_api_with_provider_info(encoded_provider_info_answer(
                &md,
                Some(provider_info_response(None)),
            ))
            .await,
        );
        let endpoints = registered
            .endpoints_for_accounts(vec![peer])
            .await
            .expect("endpoints resolve");
        assert_eq!(endpoints, vec!["http://1.2.3.4:3333".to_string()]);

        let unregistered = chain_client_over(
            mock_api_with_provider_info(encoded_provider_info_answer(&md, None)).await,
        );
        let endpoints = unregistered
            .endpoints_for_accounts(vec![peer])
            .await
            .expect("endpoints resolve");
        assert!(endpoints.is_empty());
    }

    /// A block with two different provider-lifecycle events, a settings
    /// update and a deregistration, decodes to one `ProviderChanged` for each.
    #[tokio::test]
    async fn lifecycle_events_decode_to_provider_changed() {
        let md = metadata();
        let account = provider_account();
        let account_bytes = <AccountId32 as AsRef<[u8]>>::as_ref(&account);

        let settings_updated = event_record(Value::named_variant(
            "ProviderSettingsUpdated",
            [
                ("provider", Value::from_bytes(account_bytes)),
                (
                    "settings",
                    Value::named_composite([
                        ("min_duration", Value::u128(10)),
                        ("max_duration", Value::u128(100)),
                        ("price_per_byte", Value::u128(5)),
                        ("accepting_primary", Value::bool(true)),
                        (
                            "replica_sync_price",
                            Value::unnamed_variant("None", Vec::<Value>::new()),
                        ),
                        ("accepting_extensions", Value::bool(true)),
                        ("max_capacity", Value::u128(10_000)),
                        ("min_agreement_bytes", Value::u128(0)),
                    ]),
                ),
            ],
        ));
        let deregistered = event_record(Value::named_variant(
            "ProviderDeregistered",
            [
                ("provider", Value::from_bytes(account_bytes)),
                ("stake_returned", Value::u128(1_000)),
            ],
        ));
        let events_ty = storage_value_type(&md, "System", "Events");
        let events_bytes = encode_value(
            &md,
            events_ty,
            &Value::unnamed_composite([settings_updated, deregistered]),
        );

        let api = mock_api(vec![(
            key_prefix("System", "Events"),
            array_bytes::bytes2hex("0x", &events_bytes),
        )])
        .await;
        let at = api.at_current_block().await.expect("block handle");
        let events = at.events().fetch().await.expect("events fetch");

        let decoded = decode_block_events(&events, 0).expect("events decode");
        assert!(matches!(
            decoded.as_slice(),
            [
                BlockEvent::ProviderChanged { provider: first },
                BlockEvent::ProviderChanged { provider: second },
            ] if *first == account && *second == account
        ));
    }

    /// A block that stored a new runtime yields `RuntimeUpgraded`, so the
    /// coordinator reads its chain state again instead of keeping what the old
    /// runtime served.
    #[tokio::test]
    async fn code_updated_decodes_to_runtime_upgraded() {
        use storage_subxt::api::runtime_types::{
            frame_system::{pallet::Event as SystemEvent, EventRecord, Phase},
            storage_paseo_runtime::RuntimeEvent,
        };
        let md = metadata();
        let code_updated = EventRecord {
            phase: Phase::Initialization,
            event: RuntimeEvent::System(SystemEvent::CodeUpdated {
                hash: subxt::utils::H256([1u8; 32]),
            }),
            topics: Vec::<subxt::utils::H256>::new(),
        };
        let events_ty = storage_value_type(&md, "System", "Events");
        let events_bytes = encode_value(&md, events_ty, &vec![code_updated]);
        let api = mock_api(vec![(
            key_prefix("System", "Events"),
            array_bytes::bytes2hex("0x", &events_bytes),
        )])
        .await;
        let at = api.at_current_block().await.expect("block handle");
        let events = at.events().fetch().await.expect("events fetch");

        assert!(matches!(
            decode_block_events(&events, 7)
                .expect("events decode")
                .as_slice(),
            [BlockEvent::RuntimeUpgraded { at_block: 7 }]
        ));
    }

    /// An event list that stops decoding hides every later event of the
    /// block, so the block counts as unreadable even though an earlier event
    /// decoded.
    #[tokio::test]
    async fn event_list_that_stops_decoding_yields_no_events() {
        use storage_subxt::api::runtime_types::{
            frame_system::{pallet::Event as SystemEvent, EventRecord, Phase},
            storage_paseo_runtime::RuntimeEvent,
        };
        let md = metadata();
        let code_updated = EventRecord {
            phase: Phase::Initialization,
            event: RuntimeEvent::System(SystemEvent::CodeUpdated {
                hash: subxt::utils::H256([1u8; 32]),
            }),
            topics: Vec::<subxt::utils::H256>::new(),
        };
        let events_ty = storage_value_type(&md, "System", "Events");
        let mut events_bytes = encode_value(&md, events_ty, &vec![code_updated]);
        // The length prefix now announces two events, and the second one
        // starts with a byte that is no `Phase` variant.
        assert_eq!(events_bytes[0], 1 << 2);
        events_bytes[0] = 2 << 2;
        events_bytes.push(0xff);
        let api = mock_api(vec![(
            key_prefix("System", "Events"),
            array_bytes::bytes2hex("0x", &events_bytes),
        )])
        .await;
        let at = api.at_current_block().await.expect("block handle");
        let events = at.events().fetch().await.expect("events fetch");

        assert!(events.iter().next().expect("first event").is_ok());
        assert!(decode_block_events(&events, 7).is_none());
    }

    #[tokio::test]
    async fn membership_changes_decode_to_their_bucket_ids() {
        let md = metadata();
        let api = mock_api(vec![(
            key_prefix("System", "Events"),
            array_bytes::bytes2hex("0x", encoded_membership_events(&md, &provider_account())),
        )])
        .await;

        let at = api.at_current_block().await.expect("block handle");
        let events = at.events().fetch().await.expect("events fetch");

        // Every membership-changing event contributes its bucket, duplicates
        // included (invalidation is idempotent); the provider-lifecycle event
        // carries no bucket and must be skipped.
        assert_eq!(membership_changed_bucket_ids(&events), vec![9, 7, 7, 8]);
    }

    #[tokio::test]
    async fn provider_and_agreement_changes_decode_to_their_bucket_ids() {
        let provider = || Value::from_bytes([3u8; 32]);
        let owner = || Value::from_bytes([2u8; 32]);
        let records = vec![
            event_record(Value::named_variant(
                "StorageAgreementEstablished",
                [
                    ("bucket_id", Value::u128(14)),
                    ("agreement_id", Value::unnamed_composite([Value::u128(0)])),
                    ("provider", provider()),
                    ("owner", owner()),
                    (
                        "terms",
                        Value::named_composite([
                            ("owner", owner()),
                            ("max_bytes", Value::u128(1024)),
                            ("duration", Value::u128(100)),
                            ("price_per_byte", Value::u128(1)),
                            ("valid_until", Value::u128(50)),
                            ("nonce", Value::u128(1)),
                            (
                                "bucket",
                                Value::unnamed_variant("Existing", [Value::u128(14)]),
                            ),
                            (
                                "replica_params",
                                Value::unnamed_variant("None", Vec::<Value>::new()),
                            ),
                        ]),
                    ),
                    ("payment_locked", Value::u128(1024)),
                    ("expires_at", Value::u128(150)),
                ],
            )),
            event_record(Value::named_variant(
                "AgreementToppedUp",
                [
                    ("bucket_id", Value::u128(15)),
                    ("provider", provider()),
                    ("amount", Value::u128(1)),
                    ("new_max_bytes", Value::u128(2048)),
                ],
            )),
            event_record(Value::named_variant(
                "AgreementEnded",
                [
                    ("bucket_id", Value::u128(16)),
                    ("provider", provider()),
                    ("payment_to_provider", Value::u128(0)),
                    ("burned", Value::u128(0)),
                ],
            )),
            event_record(Value::named_variant(
                "AgreementExtended",
                [
                    ("bucket_id", Value::u128(17)),
                    ("provider", provider()),
                    ("new_expires_at", Value::u128(300)),
                    ("payment", Value::u128(1)),
                ],
            )),
        ];
        let events = events_with_metadata(METADATA.to_vec(), records).await;

        assert_eq!(membership_changed_bucket_ids(&events), vec![14, 15, 16, 17]);
    }

    #[tokio::test]
    async fn blocks_without_membership_changes_decode_to_nothing() {
        let md = metadata();
        let api = mock_api(vec![(
            key_prefix("System", "Events"),
            array_bytes::bytes2hex("0x", encoded_events(&md, &provider_account())),
        )])
        .await;

        let at = api.at_current_block().await.expect("block handle");
        let events = at.events().fetch().await.expect("events fetch");

        assert!(membership_changed_bucket_ids(&events).is_empty());
    }

    /// The tracked metadata with `field` removed from the
    /// `StorageProvider::<event>` event, so a record of that event encoded
    /// against it no longer decodes against the static bindings. Expects the
    /// snapshot to be V16 metadata.
    fn metadata_without_event_field(event: &str, field: &str) -> Vec<u8> {
        use codec::{Decode, Encode};
        use subxt::ext::frame_metadata::{RuntimeMetadata, RuntimeMetadataPrefixed};

        let mut prefixed =
            RuntimeMetadataPrefixed::decode(&mut &METADATA[..]).expect("tracked metadata decodes");
        let RuntimeMetadata::V16(md) = &mut prefixed.1 else {
            panic!("tracked metadata is not V16");
        };
        let event_ty = md
            .pallets
            .iter()
            .find(|pallet| pallet.name == PALLET_NAME)
            .and_then(|pallet| pallet.event.as_ref())
            .expect("pallet has events")
            .ty
            .id;
        let ty = md
            .types
            .types
            .iter_mut()
            .find(|ty| ty.id == event_ty)
            .expect("event type in registry");
        let scale_info::TypeDef::Variant(variants) = &mut ty.ty.type_def else {
            panic!("event type is not an enum");
        };
        let variant = variants
            .variants
            .iter_mut()
            .find(|variant| variant.name == event)
            .expect("event variant");
        variant.fields.retain(|f| f.name.as_deref() != Some(field));
        prefixed.encode()
    }

    /// The events of `records`, encoded against `metadata`, fetched through a
    /// mock chain that serves `metadata`.
    async fn events_with_metadata(
        metadata: Vec<u8>,
        records: Vec<Value>,
    ) -> subxt::events::Events<PolkadotConfig> {
        let md = {
            use codec::Decode;
            subxt::Metadata::decode(&mut &metadata[..]).expect("edited metadata decodes")
        };
        let ty = storage_value_type(&md, "System", "Events");
        let events_bytes = encode_value(&md, ty, &Value::unnamed_composite(records));
        let api = mock_api_with_metadata(
            metadata,
            vec![(
                key_prefix("System", "Events"),
                array_bytes::bytes2hex("0x", &events_bytes),
            )],
        )
        .await;

        let at = api.at_current_block().await.expect("block handle");
        at.events().fetch().await.expect("events fetch")
    }

    /// A membership event whose fields do not match the static bindings
    /// escalates to `MembershipScopeUnknown` instead of being dropped.
    #[tokio::test]
    async fn undecodable_membership_event_escalates() {
        let member_set = event_record(Value::named_variant(
            "MemberSet",
            [
                ("bucket_id", Value::u128(7)),
                ("member", Value::from_bytes([3u8; 32])),
            ],
        ));
        let events = events_with_metadata(
            metadata_without_event_field("MemberSet", "role"),
            vec![member_set],
        )
        .await;
        let decoded = decode_block_events(&events, 42).expect("events decode");

        assert!(matches!(
            decoded.as_slice(),
            [BlockEvent::MembershipScopeUnknown { at_block: 42 }]
        ));
    }

    /// A lifecycle event whose fields do not match the static bindings reaches
    /// the decode, fails it and adds no `ProviderChanged`; the other events of
    /// the block still decode.
    #[tokio::test]
    async fn undecodable_lifecycle_event_is_skipped() {
        let registered = event_record(Value::named_variant(
            "ProviderRegistered",
            [(
                "provider",
                Value::from_bytes(<AccountId32 as AsRef<[u8]>>::as_ref(&provider_account())),
            )],
        ));
        let bucket_deleted = event_record(Value::named_variant(
            "BucketDeleted",
            [("bucket_id", Value::u128(8))],
        ));
        let events = events_with_metadata(
            metadata_without_event_field("ProviderRegistered", "stake"),
            vec![registered, bucket_deleted],
        )
        .await;

        // The event passes the relevance check and then fails to decode, so
        // `decode_block_events` takes its decode-failure branch, not the
        // skip.
        let registered = events
            .iter()
            .next()
            .expect("first event")
            .expect("event iterates");
        assert!(crate::event_decoding::is_other_relevant_event(&registered));
        assert!(registered.decode_as::<storage_subxt::api::Event>().is_err());

        let decoded = decode_block_events(&events, 42).expect("events decode");
        assert!(matches!(
            decoded.as_slice(),
            [BlockEvent::BucketMembershipChanged { bucket_id: 8 }]
        ));
    }

    /// End-to-end through [`SubxtFinalizedBlocks::next`]: the anchor block
    /// must come from the `StorageProviderApi::current_anchor_block` runtime
    /// API (`4242` in this mock), never the mocked header number (`42`), and
    /// `FinalizedBlock::events` must contain the block's decoded events.
    #[tokio::test]
    async fn finalized_blocks_reports_the_anchor_block_and_decoded_updates() {
        let md = metadata();
        let account = provider_account();

        let events_bytes = encoded_events(&md, &account);

        let api = mock_api(vec![(
            key_prefix("System", "Events"),
            array_bytes::bytes2hex("0x", &events_bytes),
        )])
        .await;

        let mut blocks = SubxtFinalizedBlocks {
            blocks: api.stream_blocks().await.expect("subscribe to blocks"),
        };

        let block = blocks
            .next()
            .await
            .expect("the mock serves exactly one finalized block");
        let events = block.events.expect("block should have decoded");

        assert_eq!(
            block.anchor_block,
            Some(4242),
            "anchor must come from the runtime API, not the header number (42)"
        );
        assert!(matches!(
            events.as_slice(),
            [
                BlockEvent::ProviderChanged { provider: registered },
                BlockEvent::ChallengeCreated {
                    deadline: 777,
                    index: 3,
                    bucket_id: 9,
                    provider,
                },
            ] if *registered == account && *provider == account
        ));
    }

    fn mock_genesis() -> H256 {
        H256::from_slice(&array_bytes::hex2bytes(GENESIS_HASH).unwrap())
    }

    fn unused_transport() -> ChainTransport {
        ChainTransport::Rpc {
            url: "ws://127.0.0.1:1".to_string(),
        }
    }

    #[tokio::test]
    async fn accept_publishes_a_connection_to_the_bound_chain() {
        let (chain_tx, chain_rx) = watch::channel(None);
        let follower = SubxtChainFollower::new(
            unused_transport(),
            Duration::from_secs(1),
            chain_tx,
            mock_genesis(),
        );

        let handle = ChainHandle::from_api(mock_api(vec![]).await);
        follower
            .accept(handle)
            .await
            .expect("a connection to the bound chain is accepted");

        assert!(chain_rx.borrow().is_some());
    }

    #[tokio::test]
    async fn accept_rejects_another_chain_and_publishes_nothing() {
        let other = H256::repeat_byte(0x77);
        let (chain_tx, chain_rx) = watch::channel(None);
        let follower =
            SubxtChainFollower::new(unused_transport(), Duration::from_secs(1), chain_tx, other);

        let handle = ChainHandle::from_api(mock_api(vec![]).await);
        let err = match follower.accept(handle).await {
            Err(e) => e,
            Ok(_) => panic!("a connection to another chain must be rejected"),
        };

        assert!(matches!(
            err,
            ChainClientError::ChainMismatch { expected, connected }
                if expected == other && connected == mock_genesis()
        ));
        assert!(chain_rx.borrow().is_none());
    }

    #[tokio::test]
    async fn subxt_chain_follower_connect_fails_fast_against_an_unreachable_url() {
        let (chain_tx, _chain_rx) = watch::channel(None);
        let follower = SubxtChainFollower::new(
            ChainTransport::Rpc {
                url: "ws://127.0.0.1:1".to_string(),
            },
            Duration::from_secs(5),
            chain_tx,
            H256::zero(),
        );

        let err = match follower.connect().await {
            Err(e) => e,
            Ok(_) => panic!("connect to a closed port must fail, not hang"),
        };
        assert!(
            err.to_string().contains("Failed to connect to chain"),
            "unexpected error: {err}"
        );
    }

    /// A node that accepts the TCP connection and never answers: `connect`
    /// fails at the time limit instead of hanging the reconnect loop.
    #[tokio::test(start_paused = true)]
    async fn subxt_chain_follower_connect_fails_at_the_time_limit() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let (chain_tx, chain_rx) = watch::channel(None);
        let follower = SubxtChainFollower::new(
            ChainTransport::Rpc { url },
            Duration::from_secs(1),
            chain_tx,
            H256::zero(),
        );

        let err = match follower.connect().await {
            Err(e) => e,
            Ok(_) => panic!("a node that never answers must not connect"),
        };
        assert!(
            err.to_string().contains("timed out after 1s"),
            "unexpected error: {err}"
        );
        assert!(chain_rx.borrow().is_none());
        drop(listener);
    }
}
