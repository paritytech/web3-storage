// SPDX-License-Identifier: Apache-2.0

//! Substrate client integration using subxt.
//!
//! This module provides a wrapper around subxt for interacting with
//! the storage parachain.

use crate::base::ClientError;
use crate::Signer;
use futures::StreamExt;
use sp_core::H256;
use sp_runtime::AccountId32;
use std::str::FromStr;
use storage_primitives::{AgreementId, ChunkLocation, Commitment};
use subxt::{OnlineClient, PolkadotConfig};

/// Substrate client for chain interactions.
#[derive(Clone)]
pub struct SubstrateClient {
    api: OnlineClient<PolkadotConfig>,
    signer: Option<Signer>,
}

impl SubstrateClient {
    /// Connect to a substrate node.
    pub async fn connect(ws_url: &str) -> Result<Self, ClientError> {
        let api = OnlineClient::<PolkadotConfig>::from_url(ws_url)
            .await
            .map_err(|e| ClientError::Chain(format!("Failed to connect: {e}")))?;

        Ok(Self { api, signer: None })
    }

    /// Set the signer for this client (for submitting extrinsics).
    pub fn with_signer(mut self, signer: Signer) -> Self {
        self.signer = Some(signer);
        self
    }

    /// Get the API client.
    pub fn api(&self) -> &OnlineClient<PolkadotConfig> {
        &self.api
    }

    /// Resolve the current block to read chain state at.
    ///
    /// Every read path needs this, and every one reports the same failure, so
    /// the error wrapping lives here rather than at ~20 call sites.
    pub async fn at_current_block(
        &self,
    ) -> Result<
        subxt::client::ClientAtBlock<
            PolkadotConfig,
            subxt::client::OnlineClientAtBlockImpl<PolkadotConfig>,
        >,
        ClientError,
    > {
        self.api
            .at_current_block()
            .await
            .map_err(|e| ClientError::Chain(format!("Failed to get storage: {e}")))
    }

    /// Sign `tx`, submit it and wait for finalized success. Returns the
    /// extrinsic's events.
    pub async fn submit(
        &self,
        tx: &impl subxt::tx::Payload,
    ) -> Result<subxt::extrinsics::ExtrinsicEvents<PolkadotConfig>, ClientError> {
        let signer = self.signer()?;
        self.api()
            .at_current_block()
            .await
            .map_err(|e| ClientError::Chain(format!("Failed to submit tx: {e}")))?
            .transactions()
            .sign_and_submit_then_watch_default(tx, signer)
            .await
            .map_err(|e| ClientError::Chain(format!("Failed to submit tx: {e}")))?
            .wait_for_finalized_success()
            .await
            .map_err(|e| ClientError::Chain(format!("Transaction failed: {e}")))
    }

    /// Get the signer if available.
    pub fn signer(&self) -> Result<&Signer, ClientError> {
        self.signer
            .as_ref()
            .ok_or_else(|| ClientError::Config("No signer configured".to_string()))
    }

    /// Parse an SS58 account ID string into AccountId32.
    pub fn parse_account(account: &str) -> Result<AccountId32, ClientError> {
        AccountId32::from_str(account)
            .map_err(|e| ClientError::Config(format!("Invalid account ID: {e}")))
    }

    /// Subscribe to finalized blocks.
    pub async fn subscribe_finalized_blocks(
        &self,
    ) -> Result<impl StreamExt<Item = Result<H256, ClientError>>, ClientError> {
        let stream = self
            .api
            .stream_blocks()
            .await
            .map_err(|e| ClientError::Chain(format!("Failed to subscribe: {e}")))?;

        Ok(stream.map(|result| {
            result
                .map(|block| {
                    let hash = block.hash();
                    H256::from_slice(hash.as_ref())
                })
                .map_err(|e| ClientError::Chain(format!("Block stream error: {e}")))
        }))
    }
}

/// Extrinsic payload builders over the generated `storage_subxt` bindings.
///
/// Thin wrappers keeping the SDK-type → runtime-type conversions in one
/// place; the returned static payloads validate against the runtime
/// metadata at submission time.
pub mod extrinsics {
    use super::*;
    use crate::convert;
    use storage_subxt::api;
    use storage_subxt::api::runtime_types;
    use subxt::tx::Payload;

    /// Create a register_provider extrinsic payload.
    pub fn register_provider(multiaddr: Vec<u8>, public_key: Vec<u8>, stake: u128) -> impl Payload {
        api::tx().storage_provider().register_provider(
            convert::bounded(multiaddr),
            convert::bounded(public_key),
            stake,
        )
    }

    /// Create an update_provider_settings extrinsic payload.
    ///
    /// # Parameters
    /// - `min_duration`: Minimum agreement duration
    /// - `max_duration`: Maximum agreement duration
    /// - `price_per_byte`: Price per byte per block
    /// - `accepting_primary`: Whether accepting primary agreements
    /// - `replica_sync_price`: Price for replica sync (None = not accepting replicas)
    /// - `accepting_extensions`: Whether accepting extensions
    /// - `max_capacity`: Maximum storage capacity in bytes (0 = unlimited)
    /// - `min_agreement_bytes`: Smallest agreement size in bytes (0 = no minimum)
    #[allow(clippy::too_many_arguments)]
    pub fn update_provider_settings(
        min_duration: u32,
        max_duration: u32,
        price_per_byte: u128,
        accepting_primary: bool,
        replica_sync_price: Option<u128>,
        accepting_extensions: bool,
        max_capacity: u64,
        min_agreement_bytes: u64,
    ) -> impl Payload {
        let settings = runtime_types::pallet_storage_provider::types::ProviderSettings {
            min_duration,
            max_duration,
            price_per_byte,
            accepting_primary,
            replica_sync_price,
            accepting_extensions,
            max_capacity,
            min_agreement_bytes,
        };
        api::tx()
            .storage_provider()
            .update_provider_settings(settings)
    }

    /// Build a `create_bucket` extrinsic payload.
    pub fn create_bucket(
        min_providers: u32,
        visibility: storage_primitives::Visibility,
    ) -> impl Payload {
        api::tx()
            .storage_provider()
            .create_bucket(min_providers, convert::visibility(visibility))
    }

    /// Build a `create_bucket_with_primary` extrinsic payload.
    ///
    /// Bundles the SCALE-encoded provider-signed terms and signature into
    /// the call shape the pallet expects. The chain hashes
    /// `blake2_256(TERM_CONTEXT | SCALE(terms))` and verifies the
    /// signature against the provider's registered public key.
    pub fn create_bucket_with_primary(
        provider: AccountId32,
        terms: &crate::agreement::AgreementTermsOf,
        sig: &sp_runtime::MultiSignature,
        visibility: storage_primitives::Visibility,
    ) -> impl Payload {
        api::tx().storage_provider().create_bucket_with_primary(
            convert::to_subxt_account(&provider),
            convert::agreement_terms(terms),
            convert::multisig(sig),
            convert::visibility(visibility),
        )
    }

    /// Build an `add_primary_provider` extrinsic payload (admin only).
    pub fn add_primary_provider(
        bucket_id: u64,
        provider: AccountId32,
        terms: &crate::agreement::AgreementTermsOf,
        sig: &sp_runtime::MultiSignature,
    ) -> impl Payload {
        api::tx().storage_provider().add_primary_provider(
            bucket_id,
            convert::to_subxt_account(&provider),
            convert::agreement_terms(terms),
            convert::multisig(sig),
        )
    }

    /// Build a `set_bucket_visibility` extrinsic payload (admin only).
    pub fn set_bucket_visibility(
        bucket_id: u64,
        visibility: storage_primitives::Visibility,
    ) -> impl Payload {
        api::tx()
            .storage_provider()
            .set_bucket_visibility(bucket_id, convert::visibility(visibility))
    }

    /// Create a checkpoint extrinsic payload to submit an on-chain snapshot.
    pub fn checkpoint(
        bucket_id: u64,
        commitment: Commitment,
        signatures: &[(AccountId32, sp_runtime::MultiSignature)],
    ) -> impl Payload {
        let sigs = signatures
            .iter()
            .map(|(account, sig)| (convert::to_subxt_account(account), convert::multisig(sig)))
            .collect();

        api::tx().storage_provider().checkpoint(
            bucket_id,
            convert::commitment(&commitment),
            convert::bounded(sigs),
        )
    }

    /// Create a challenge_checkpoint extrinsic payload.
    pub fn challenge_checkpoint(
        bucket_id: u64,
        provider: AccountId32,
        target: ChunkLocation,
    ) -> impl Payload {
        api::tx().storage_provider().challenge_checkpoint(
            bucket_id,
            convert::to_subxt_account(&provider),
            convert::chunk_location(&target),
        )
    }

    /// Create a challenge_offchain extrinsic payload.
    ///
    /// Uses the provider's off-chain signature instead of an on-chain checkpoint.
    pub fn challenge_offchain(
        bucket_id: u64,
        provider: AccountId32,
        agreement_id: AgreementId,
        commitment: Commitment,
        target: ChunkLocation,
        provider_signature: &sp_runtime::MultiSignature,
    ) -> impl Payload {
        api::tx().storage_provider().challenge_offchain(
            bucket_id,
            convert::to_subxt_account(&provider),
            agreement_id.into(),
            convert::commitment(&commitment),
            convert::chunk_location(&target),
            convert::multisig(provider_signature),
        )
    }

    /// Create an add_stake extrinsic payload.
    pub fn add_stake(amount: u128) -> impl Payload {
        api::tx().storage_provider().add_stake(amount)
    }

    /// Create a deregister_provider extrinsic payload.
    pub fn deregister_provider() -> impl Payload {
        api::tx().storage_provider().deregister_provider()
    }

    /// Create a confirm_replica_sync extrinsic payload.
    pub fn confirm_replica_sync(
        bucket_id: u64,
        roots: [Option<H256>; 7],
        signature: &sp_runtime::MultiSignature,
    ) -> impl Payload {
        api::tx().storage_provider().confirm_replica_sync(
            bucket_id,
            roots,
            convert::multisig(signature),
        )
    }

    /// Create a challenge_replica extrinsic payload.
    pub fn challenge_replica(
        bucket_id: u64,
        provider: AccountId32,
        target: ChunkLocation,
    ) -> impl Payload {
        api::tx().storage_provider().challenge_replica(
            bucket_id,
            convert::to_subxt_account(&provider),
            convert::chunk_location(&target),
        )
    }

    /// Create a set_member extrinsic payload (add or update a bucket member's role).
    pub fn set_member(
        bucket_id: u64,
        member: AccountId32,
        role: storage_primitives::Role,
    ) -> impl Payload {
        api::tx().storage_provider().set_member(
            bucket_id,
            convert::to_subxt_account(&member),
            convert::role(role),
        )
    }

    /// Create a remove_member extrinsic payload.
    pub fn remove_bucket_member(bucket_id: u64, member: AccountId32) -> impl Payload {
        api::tx()
            .storage_provider()
            .remove_member(bucket_id, convert::to_subxt_account(&member))
    }

    /// Create a freeze_bucket extrinsic payload.
    ///
    /// The chain uses the current snapshot's start_seq to set the freeze point.
    pub fn freeze_bucket(bucket_id: u64) -> impl Payload {
        api::tx().storage_provider().freeze_bucket(bucket_id)
    }

    /// Create an extend_agreement extrinsic payload.
    pub fn extend_agreement(
        bucket_id: u64,
        provider: AccountId32,
        additional_duration: u32,
        max_payment: u128,
    ) -> impl Payload {
        api::tx().storage_provider().extend_agreement(
            bucket_id,
            convert::to_subxt_account(&provider),
            additional_duration,
            max_payment,
        )
    }

    /// Create a top_up_agreement extrinsic payload.
    pub fn top_up_agreement(
        bucket_id: u64,
        provider: AccountId32,
        additional_bytes: u64,
        max_payment: u128,
    ) -> impl Payload {
        api::tx().storage_provider().top_up_agreement(
            bucket_id,
            convert::to_subxt_account(&provider),
            additional_bytes,
            max_payment,
        )
    }

    /// Create a transfer_agreement_ownership extrinsic payload.
    pub fn transfer_agreement_ownership(
        bucket_id: u64,
        provider: AccountId32,
        new_owner: AccountId32,
    ) -> impl Payload {
        api::tx().storage_provider().transfer_agreement_ownership(
            bucket_id,
            convert::to_subxt_account(&provider),
            convert::to_subxt_account(&new_owner),
        )
    }

    /// Create an end_agreement extrinsic payload.
    pub fn end_agreement(
        bucket_id: u64,
        provider: AccountId32,
        action: storage_primitives::EndAction,
    ) -> impl Payload {
        api::tx().storage_provider().end_agreement(
            bucket_id,
            convert::to_subxt_account(&provider),
            convert::end_action(action),
        )
    }

    /// Create a set_extensions_blocked extrinsic payload (provider-side call).
    pub fn set_extensions_blocked(bucket_id: u64, blocked: bool) -> impl Payload {
        api::tx()
            .storage_provider()
            .set_extensions_blocked(bucket_id, blocked)
    }

    /// Create a respond_to_challenge extrinsic payload with a Proof response.
    pub fn respond_to_challenge_proof(
        challenge_id: (u32, u16),
        chunk_data: &[u8],
        mmr_proof: &storage_primitives::MmrProof,
        chunk_proof: &[H256],
    ) -> impl Payload {
        let response = runtime_types::pallet_storage_provider::types::ChallengeResponse::Proof {
            chunk_data: convert::bounded(chunk_data.to_vec()),
            mmr_proof: convert::mmr_proof(mmr_proof),
            chunk_proof: chunk_proof.to_vec(),
        };

        api::tx().storage_provider().respond_to_challenge(
            convert::challenge_id(challenge_id.0, challenge_id.1),
            response,
        )
    }

    /// Create a cancel_challenge extrinsic payload.
    pub fn cancel_challenge(challenge_id: (u32, u16)) -> impl Payload {
        api::tx()
            .storage_provider()
            .cancel_challenge(convert::challenge_id(challenge_id.0, challenge_id.1))
    }

    /// Create a resolve_expired_challenge extrinsic payload.
    pub fn resolve_expired_challenge(challenge_id: (u32, u16)) -> impl Payload {
        api::tx()
            .storage_provider()
            .resolve_expired_challenge(convert::challenge_id(challenge_id.0, challenge_id.1))
    }
}

// Helper functions for common operations

/// Decode a storage entry's key, or `None` (with a warning naming `entry`) if
/// it cannot be decoded — so map scans skip an unreadable row instead of
/// failing the whole iteration.
pub fn decoded_key<Addr>(
    kv: &subxt::storage::StorageKeyValue<'_, Addr>,
    entry: &str,
) -> Option<Addr::KeyParts>
where
    Addr: subxt::storage::Address,
{
    match kv.key().and_then(|k| k.decode()) {
        Ok(parts) => Some(parts),
        Err(e) => {
            tracing::warn!("Failed to decode {entry} storage key: {e}");
            None
        }
    }
}

/// The pallet's anchor block — the clock every on-chain duration is measured
/// against — via the `StorageProviderApi::current_anchor_block` runtime API.
/// Compare anchor-denominated values (deadlines, expiries, `checkpoint_block`)
/// against this, never the parachain height.
pub async fn fetch_current_anchor_block<C>(
    at: &subxt::client::ClientAtBlock<PolkadotConfig, C>,
) -> Result<u32, ClientError>
where
    C: subxt::client::OnlineClientAtBlockT<PolkadotConfig>,
{
    // `unvalidated`: see the `storage-subxt` crate docs.
    let payload = storage_subxt::api::runtime_apis()
        .storage_provider_api()
        .current_anchor_block()
        .unvalidated();
    at.runtime_apis().call(payload).await.map_err(|e| {
        ClientError::Chain(format!("current_anchor_block runtime API call failed: {e}"))
    })
}

/// The bucket id from the `BucketCreated` event that a bucket-creating
/// extrinsic emits.
pub fn created_bucket_id(
    events: &subxt::extrinsics::ExtrinsicEvents<PolkadotConfig>,
) -> Result<storage_primitives::BucketId, ClientError> {
    let created = events
        .find_first::<storage_subxt::api::storage_provider::events::BucketCreated>()
        .ok_or_else(|| {
            ClientError::Chain("BucketCreated event not found in transaction".to_string())
        })?
        .map_err(|e| ClientError::Chain(format!("Failed to decode BucketCreated event: {e}")))?;
    Ok(created.bucket_id)
}

/// Read `StorageProvider::Buckets(bucket_id)` at `at`, or `None` if the bucket
/// does not exist.
pub async fn fetch_bucket<C>(
    at: &subxt::client::ClientAtBlock<PolkadotConfig, C>,
    bucket_id: storage_primitives::BucketId,
) -> Result<
    Option<storage_subxt::api::runtime_types::pallet_storage_provider::types::Bucket>,
    ClientError,
>
where
    C: subxt::client::OnlineClientAtBlockT<PolkadotConfig>,
{
    let value = at
        .storage()
        .try_fetch(
            storage_subxt::api::storage().storage_provider().buckets(),
            (bucket_id,),
        )
        .await
        .map_err(|e| ClientError::Chain(format!("Failed to fetch bucket: {e}")))?;
    value
        .map(|v| {
            v.decode()
                .map_err(|e| ClientError::Chain(format!("Failed to decode bucket: {e}")))
        })
        .transpose()
}

/// Page size requested from the `bucket_members` runtime API. The runtime
/// can return fewer.
const BUCKET_MEMBERS_PAGE_LIMIT: u32 = 256;

/// Members of `bucket_id` and their roles, read through the `bucket_members`
/// runtime API at `at`, page by page. `member_count` must be
/// `Bucket::member_count` at the same block.
pub async fn fetch_bucket_members<C>(
    at: &subxt::client::ClientAtBlock<PolkadotConfig, C>,
    bucket_id: storage_primitives::BucketId,
    member_count: u32,
) -> Result<Vec<(AccountId32, storage_primitives::Role)>, ClientError>
where
    C: subxt::client::OnlineClientAtBlockT<PolkadotConfig>,
{
    read_member_pages(bucket_id, member_count, |start_after| async move {
        at.runtime_apis()
            .call(
                storage_subxt::api::runtime_apis()
                    .storage_provider_api()
                    .bucket_members(bucket_id, start_after, BUCKET_MEMBERS_PAGE_LIMIT),
            )
            .await
            .map_err(|e| ClientError::Chain(format!("bucket_members runtime API failed: {e}")))
    })
    .await
}

/// Reads pages with `read_page`, which takes the exclusive cursor, until an
/// empty page or until `member_count` members are read. Fails when a page
/// ends at the cursor it started after.
async fn read_member_pages<ReadPage, Page, R>(
    bucket_id: storage_primitives::BucketId,
    member_count: u32,
    mut read_page: ReadPage,
) -> Result<Vec<(AccountId32, storage_primitives::Role)>, ClientError>
where
    ReadPage: FnMut(Option<subxt::utils::AccountId32>) -> Page,
    Page: std::future::Future<Output = Result<Vec<(subxt::utils::AccountId32, R)>, ClientError>>,
    R: Into<storage_primitives::Role>,
{
    let mut members = Vec::new();
    let mut start_after = None;
    loop {
        let page = read_page(start_after).await?;
        let Some(last) = page.last().map(|(account, _)| *account) else {
            if members.len() != member_count as usize {
                tracing::warn!(
                    bucket_id,
                    member_count,
                    read = members.len(),
                    "bucket_members returned a different number of members than member_count"
                );
            }
            return Ok(members);
        };
        // The cursor is exclusive, so a page that ends at it is a repeat.
        if Some(last) == start_after {
            return Err(ClientError::Chain(format!(
                "bucket_members repeated a page for bucket {bucket_id}"
            )));
        }
        members.extend(
            page.into_iter()
                .map(|(account, role)| (AccountId32::new(account.0), role.into())),
        );
        if members.len() == member_count as usize {
            return Ok(members);
        }
        start_after = Some(last);
    }
}

/// Ids of the buckets `account` is a member of, owned or shared, read from
/// `StorageProvider::MemberBuckets` at `at`. Empty if the account has none.
pub async fn fetch_member_bucket_ids<C>(
    at: &subxt::client::ClientAtBlock<PolkadotConfig, C>,
    account: &AccountId32,
) -> Result<Vec<storage_primitives::BucketId>, ClientError>
where
    C: subxt::client::OnlineClientAtBlockT<PolkadotConfig>,
{
    let value = at
        .storage()
        .try_fetch(
            storage_subxt::api::storage()
                .storage_provider()
                .member_buckets(),
            (crate::convert::to_subxt_account(account),),
        )
        .await
        .map_err(|e| ClientError::Chain(format!("Failed to fetch member buckets: {e}")))?;
    let Some(value) = value else {
        return Ok(vec![]);
    };
    let bucket_ids = value
        .decode()
        .map_err(|e| ClientError::Chain(format!("Failed to decode member buckets: {e}")))?;
    Ok(crate::convert::unbounded(bucket_ids))
}

/// Decode a provider-emitted signature — `0x`-prefixed hex of a SCALE-encoded
/// [`sp_runtime::MultiSignature`], the wire format every provider-node signing
/// endpoint uses — back into the typed value.
///
/// Decoding must consume the input exactly: a value with trailing bytes is
/// rejected rather than silently truncated, so this agrees with the JS SDK's
/// per-variant length check on the same wire format.
pub fn decode_multi_signature(sig_hex: &str) -> Result<sp_runtime::MultiSignature, ClientError> {
    use codec::DecodeAll;
    let bytes = array_bytes::hex2bytes(sig_hex)
        .map_err(|e| ClientError::Serialization(format!("{e:?}")))?;
    sp_runtime::MultiSignature::decode_all(&mut &bytes[..])
        .map_err(|e| ClientError::Serialization(format!("invalid SCALE MultiSignature: {e}")))
}

/// Parse a hex string to H256.
pub fn parse_h256(hex: &str) -> Result<H256, ClientError> {
    hex.parse()
        .map_err(|e| ClientError::Serialization(format!("Invalid H256 hex: {e}")))
}

/// Convert H256 to hex string.
pub fn h256_to_hex(hash: &H256) -> String {
    format!("{hash:#x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_h256_rejects_a_hash_of_wrong_length() {
        assert!(parse_h256(&format!("0x{}", "ab".repeat(31))).is_err());
        assert_eq!(
            parse_h256(&format!("0x{}", "ab".repeat(32))).unwrap(),
            H256::repeat_byte(0xab)
        );
    }
    /// Runs [`read_member_pages`] over `stored` members in pages of at most
    /// `page_size`. Returns the result and the cursor of every request.
    /// `ignore_cursor` makes every request return the first page.
    async fn read_members(
        stored: u8,
        page_size: usize,
        member_count: u32,
        ignore_cursor: bool,
    ) -> (
        Result<Vec<(AccountId32, storage_primitives::Role)>, ClientError>,
        Vec<Option<u8>>,
    ) {
        let mut cursors = Vec::new();
        let result = read_member_pages(1, member_count, |start_after| {
            let cursor = start_after.map(|account| account.0[0]);
            cursors.push(cursor);
            let first = match cursor {
                Some(last) if !ignore_cursor => last + 1,
                _ => 0,
            };
            let page = (first..stored)
                .take(page_size)
                .map(|n| {
                    (
                        subxt::utils::AccountId32([n; 32]),
                        storage_primitives::Role::Reader,
                    )
                })
                .collect();
            std::future::ready(Ok(page))
        })
        .await;
        (result, cursors)
    }

    #[tokio::test]
    async fn member_paging_stops_when_member_count_members_are_read() {
        let (members, cursors) = read_members(5, 2, 5, false).await;
        let members = members.unwrap();
        assert_eq!(members.len(), 5);
        assert_eq!(
            members[4],
            (AccountId32::new([4; 32]), storage_primitives::Role::Reader)
        );
        // No request for an empty page after the fifth member.
        assert_eq!(cursors, [None, Some(1), Some(3)]);
    }

    #[tokio::test]
    async fn member_paging_reads_to_an_empty_page_when_member_count_differs() {
        // More members than `member_count`.
        let (members, cursors) = read_members(5, 2, 3, false).await;
        assert_eq!(members.unwrap().len(), 5);
        assert_eq!(cursors, [None, Some(1), Some(3), Some(4)]);

        // Fewer members than `member_count`.
        let (members, cursors) = read_members(2, 2, 9, false).await;
        assert_eq!(members.unwrap().len(), 2);
        assert_eq!(cursors, [None, Some(1)]);
    }

    #[tokio::test]
    async fn member_paging_fails_on_a_repeated_page() {
        let (result, cursors) = read_members(5, 2, 5, true).await;
        assert!(matches!(result, Err(ClientError::Chain(e)) if e.contains("repeated a page")));
        assert_eq!(cursors, [None, Some(1)]);
    }

    #[tokio::test]
    async fn member_paging_returns_a_read_error() {
        let result = read_member_pages(1, 5, |_| {
            std::future::ready(Err::<Vec<(_, storage_primitives::Role)>, _>(
                ClientError::Chain("chain down".into()),
            ))
        })
        .await;
        assert!(matches!(result, Err(ClientError::Chain(e)) if e == "chain down"));
    }
}
