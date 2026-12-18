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

    /// `provider`'s agreement on `bucket_id` at the current block, as
    /// [`StorageUserClient::with_agreement`](crate::StorageUserClient::with_agreement)
    /// takes it. `None` when the provider has no agreement on the bucket or
    /// is not registered.
    pub async fn provider_agreement(
        &self,
        bucket_id: storage_primitives::BucketId,
        provider: &AccountId32,
    ) -> Result<Option<crate::ProviderAgreement>, ClientError> {
        let at = self.at_current_block().await?;
        let Some(agreement_id) = fetch_agreement_id(&at, bucket_id, provider).await? else {
            return Ok(None);
        };
        let registration = at
            .storage()
            .try_fetch(
                storage_subxt::api::storage().storage_provider().providers(),
                (crate::convert::to_subxt_account(provider),),
            )
            .await
            .map_err(|e| ClientError::Chain(format!("Failed to fetch provider: {e}")))?;
        let Some(registration) = registration else {
            return Ok(None);
        };
        let registration = registration
            .decode()
            .map_err(|e| ClientError::Chain(format!("Failed to decode provider: {e}")))?;
        Ok(Some(crate::ProviderAgreement {
            agreement_id,
            genesis_hash: H256(self.api.genesis_hash().0),
            provider_public_key: crate::convert::unbounded(registration.public_key),
            provider: provider.clone(),
            chain: Some(self.clone()),
        }))
    }

    /// The chain checks of a commit, at the current block. `provider`'s
    /// agreement on the bucket must have the commit's `agreement_id` and must
    /// not have expired, otherwise this fails with
    /// [`ClientError::VoidCommitment`]. The commitment must have the
    /// `start_seq` of the bucket's on-chain snapshot and at least its
    /// `leaf_count`, otherwise this fails with
    /// [`ClientError::BaseSuperseded`].
    pub async fn check_commit(
        &self,
        bucket_id: storage_primitives::BucketId,
        provider: &AccountId32,
        commit: &crate::CommitResponse,
    ) -> Result<(), ClientError> {
        let at = self.at_current_block().await?;
        let agreement = fetch_agreement_id_and_expiry(&at, bucket_id, provider).await?;
        let now = fetch_current_anchor_block(&at).await?;
        let snapshot = fetch_snapshot(&at, bucket_id).await?.unwrap_or_default();
        if let Some(reason) = void_reason(agreement, now, commit) {
            return Err(ClientError::VoidCommitment(reason));
        }
        if !contains_snapshot(commit, &snapshot) {
            return Err(ClientError::BaseSuperseded(snapshot));
        }
        Ok(())
    }

    /// The commitment of the bucket's on-chain snapshot at the current
    /// block, or the empty MMR at `start_seq` 0 if the bucket has none.
    pub async fn snapshot(
        &self,
        bucket_id: storage_primitives::BucketId,
    ) -> Result<storage_primitives::Commitment, ClientError> {
        let at = self.at_current_block().await?;
        Ok(fetch_snapshot(&at, bucket_id).await?.unwrap_or_default())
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
    /// `consistency_proof` is required for an append to a snapshot with
    /// leaves and must be `None` otherwise.
    pub fn checkpoint(
        bucket_id: u64,
        commitment: Commitment,
        consistency_proof: Option<&storage_primitives::MmrConsistencyProof>,
        signatures: &[(AccountId32, sp_runtime::MultiSignature)],
    ) -> impl Payload {
        let sigs = signatures
            .iter()
            .map(|(account, sig)| (convert::to_subxt_account(account), convert::multisig(sig)))
            .collect();

        api::tx().storage_provider().checkpoint(
            bucket_id,
            convert::commitment(&commitment),
            consistency_proof.map(convert::consistency_proof),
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

/// Why the agreement makes `commit` void, or `None` when it does not.
/// `agreement` is the id and `expires_at` of the provider's agreement on the
/// bucket, and `now` the anchor block.
fn void_reason(
    agreement: Option<(AgreementId, u32)>,
    now: u32,
    commit: &crate::CommitResponse,
) -> Option<String> {
    let id = commit.agreement_id.0;
    let Some((_, expires_at)) = agreement.filter(|(on_chain, _)| *on_chain == commit.agreement_id)
    else {
        return Some(format!("the provider has no agreement {id} on the bucket"));
    };
    if now >= expires_at {
        return Some(format!(
            "agreement {id} expired at anchor block {expires_at}, the current anchor block is {now}"
        ));
    }
    None
}

/// Whether `commit` has the `start_seq` of `snapshot` and at least its
/// `leaf_count`.
fn contains_snapshot(
    commit: &crate::CommitResponse,
    snapshot: &storage_primitives::Commitment,
) -> bool {
    commit.start_seq == snapshot.start_seq && commit.leaf_count >= snapshot.leaf_count
}

/// The on-chain snapshot of `bucket_id` at `at`, or `None` when the bucket
/// has none or does not exist.
pub async fn fetch_snapshot<C>(
    at: &subxt::client::ClientAtBlock<PolkadotConfig, C>,
    bucket_id: storage_primitives::BucketId,
) -> Result<Option<storage_primitives::Commitment>, ClientError>
where
    C: subxt::client::OnlineClientAtBlockT<PolkadotConfig>,
{
    let Some(bucket) = fetch_bucket(at, bucket_id).await? else {
        return Ok(None);
    };
    Ok(bucket
        .snapshot
        .map(|s| crate::convert::to_sp_commitment(&s.commitment)))
}

/// The id of `provider`'s agreement on `bucket_id` at `at`, or `None` when the
/// provider has no agreement on the bucket.
pub async fn fetch_agreement_id<C>(
    at: &subxt::client::ClientAtBlock<PolkadotConfig, C>,
    bucket_id: storage_primitives::BucketId,
    provider: &AccountId32,
) -> Result<Option<AgreementId>, ClientError>
where
    C: subxt::client::OnlineClientAtBlockT<PolkadotConfig>,
{
    let agreement = fetch_agreement_id_and_expiry(at, bucket_id, provider).await?;
    Ok(agreement.map(|(agreement_id, _)| agreement_id))
}

/// The id and `expires_at` of `provider`'s agreement on `bucket_id` at `at`,
/// or `None` when the provider has no agreement on the bucket.
async fn fetch_agreement_id_and_expiry<C>(
    at: &subxt::client::ClientAtBlock<PolkadotConfig, C>,
    bucket_id: storage_primitives::BucketId,
    provider: &AccountId32,
) -> Result<Option<(AgreementId, u32)>, ClientError>
where
    C: subxt::client::OnlineClientAtBlockT<PolkadotConfig>,
{
    let value = at
        .storage()
        .try_fetch(
            storage_subxt::api::storage()
                .storage_provider()
                .storage_agreements(),
            (bucket_id, crate::convert::to_subxt_account(provider)),
        )
        .await
        .map_err(|e| ClientError::Chain(format!("Failed to fetch agreement: {e}")))?;
    value
        .map(|v| {
            v.decode()
                .map(|agreement| (agreement.agreement_id.into(), agreement.expires_at))
                .map_err(|e| ClientError::Chain(format!("Failed to decode agreement: {e}")))
        })
        .transpose()
}

/// Largest page the `bucket_members` runtime API returns.
const BUCKET_MEMBERS_PAGE_LIMIT: u32 = 256;

/// Members of `bucket_id` and their roles, read through the `bucket_members`
/// runtime API at `at`, page by page.
pub async fn fetch_bucket_members<C>(
    at: &subxt::client::ClientAtBlock<PolkadotConfig, C>,
    bucket_id: storage_primitives::BucketId,
) -> Result<Vec<(AccountId32, storage_primitives::Role)>, ClientError>
where
    C: subxt::client::OnlineClientAtBlockT<PolkadotConfig>,
{
    let mut members = Vec::new();
    let mut start_after = None;
    loop {
        let page = at
            .runtime_apis()
            .call(
                storage_subxt::api::runtime_apis()
                    .storage_provider_api()
                    .bucket_members(bucket_id, start_after.take(), BUCKET_MEMBERS_PAGE_LIMIT),
            )
            .await
            .map_err(|e| ClientError::Chain(format!("bucket_members runtime API failed: {e}")))?;
        let full = page.len() >= BUCKET_MEMBERS_PAGE_LIMIT as usize;
        start_after = page.last().map(|(account, _)| *account);
        members.extend(page.into_iter().map(|(account, role)| {
            (
                AccountId32::new(account.0),
                storage_primitives::Role::from(role),
            )
        }));
        if !full {
            return Ok(members);
        }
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

    /// A commit result under agreement 7 with the range `start_seq..`,
    /// `leaf_count` leaves.
    fn commit(start_seq: u64, leaf_count: u64) -> crate::CommitResponse {
        crate::CommitResponse {
            agreement_id: AgreementId(7),
            mmr_root: H256::zero(),
            start_seq,
            leaf_count,
            leaf_indices: Vec::new(),
            provider_signature: sp_runtime::MultiSignature::Sr25519([0u8; 64].into()),
        }
    }

    fn snapshot(start_seq: u64, leaf_count: u64) -> storage_primitives::Commitment {
        storage_primitives::Commitment {
            mmr_root: H256::zero(),
            start_seq,
            leaf_count,
        }
    }

    /// The agreement must have the commit's id and `now < expires_at`.
    #[test]
    fn void_reason_checks_the_agreement() {
        let agreement = Some((AgreementId(7), 100));
        assert_eq!(void_reason(agreement, 99, &commit(0, 1)), None);
        let expired = void_reason(agreement, 100, &commit(0, 1)).unwrap();
        assert!(expired.contains("expired at anchor block 100"), "{expired}");
        for other in [None, Some((AgreementId(8), 100))] {
            let reason = void_reason(other, 99, &commit(0, 1)).unwrap();
            assert!(reason.contains("no agreement 7"), "{reason}");
        }
    }

    /// The commitment must have the snapshot's `start_seq` and at least its
    /// `leaf_count`. A bucket without a snapshot has the empty MMR at
    /// `start_seq` 0.
    #[test]
    fn contains_snapshot_checks_start_seq_and_leaf_count() {
        let contains = |snapshot: storage_primitives::Commitment, commit: crate::CommitResponse| {
            contains_snapshot(&commit, &snapshot)
        };
        assert!(contains(snapshot(5, 10), commit(5, 10)));
        assert!(contains(snapshot(5, 10), commit(5, 11)));
        assert!(!contains(snapshot(5, 10), commit(5, 9)));
        assert!(!contains(snapshot(5, 10), commit(4, 11)));
        assert!(contains(Default::default(), commit(0, 0)));
        assert!(!contains(Default::default(), commit(1, 3)));
    }

    #[test]
    fn parse_h256_rejects_a_hash_of_wrong_length() {
        assert!(parse_h256(&format!("0x{}", "ab".repeat(31))).is_err());
        assert_eq!(
            parse_h256(&format!("0x{}", "ab".repeat(32))).unwrap(),
            H256::repeat_byte(0xab)
        );
    }
}
