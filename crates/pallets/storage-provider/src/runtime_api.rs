// SPDX-License-Identifier: Apache-2.0

//! Runtime API for querying storage provider pallet state.
//!
//! This provides read-only queries for applications to discover providers,
//! bucket state, agreements, and challenges without submitting transactions.

extern crate alloc;

use crate::{BucketSnapshot, ProviderRole};
use alloc::vec::Vec;
use codec::{Decode, Encode};
use scale_info::TypeInfo;
use storage_primitives::{AgreementId, BucketId, ChunkLocation, Commitment, Role, Visibility};

/// Provider information returned by runtime API.
#[derive(Clone, PartialEq, Eq, Encode, Decode, TypeInfo, Debug)]
#[cfg_attr(feature = "std", derive(serde::Serialize, serde::Deserialize))]
pub struct ProviderInfoResponse<Balance, BlockNumber> {
    /// Network address clients connect to.
    pub multiaddr: Vec<u8>,
    /// Raw public key the provider signs with.
    pub public_key: Vec<u8>,
    /// Stake currently locked.
    pub stake: Balance,
    /// Bytes committed across live agreements.
    pub committed_bytes: u64,
    /// Shortest agreement accepted, in anchor blocks.
    pub min_duration: BlockNumber,
    /// Longest agreement accepted, in anchor blocks.
    pub max_duration: BlockNumber,
    /// Price per byte per anchor block.
    pub price_per_byte: Balance,
    /// Whether new primary agreements are accepted.
    pub accepting_primary: bool,
    /// Payment per confirmed replica sync; `None` means no replica
    /// agreements.
    pub replica_sync_price: Option<Balance>,
    /// Whether agreement extensions are accepted.
    pub accepting_extensions: bool,
    /// Maximum storage capacity in bytes (0 = unlimited).
    pub max_capacity: u64,
    /// Smallest agreement size, in bytes, that the provider accepts
    /// (0 = no minimum).
    pub min_agreement_bytes: u64,
    /// Available capacity in bytes (None if unlimited).
    pub available_capacity: Option<u64>,
    /// Historical, quality-signal statistics for this provider.
    pub stats: ProviderStatsInfo<Balance, BlockNumber>,
}

/// Historical, quality-signal statistics for a provider, returned as a
/// group by runtime API so clients can consume "track record" separately
/// from settings and connection info.
#[derive(Clone, PartialEq, Eq, Encode, Decode, TypeInfo, Debug)]
#[cfg_attr(feature = "std", derive(serde::Serialize, serde::Deserialize))]
pub struct ProviderStatsInfo<Balance, BlockNumber> {
    /// Anchor block of registration.
    pub registered_at: BlockNumber,
    /// Agreements ever opened.
    pub agreements_total: u32,
    /// Agreements extended at least once.
    pub agreements_extended: u32,
    /// Agreements that ran to expiry without an extension.
    pub agreements_not_extended: u32,
    /// Agreements the owner closed with a burn.
    pub agreements_burned: u32,
    /// Total payment burned in those agreements, without the burn premiums.
    pub amount_burned: Balance,
    /// Lifetime cumulative quota ever committed — NOT current usage.
    pub total_bytes_committed: u64,
    /// Successfully defended challenges from authorized challengers
    /// (member/agreement owner at creation). Counted at resolution.
    pub challenges_received_authorized: u32,
    /// Same, for general-public challengers.
    pub challenges_received_public: u32,
    /// Challenges lost, each of which slashed the provider.
    pub challenges_failed: u32,
    /// Total payment ever received for storage service. Never resets, not
    /// even on a slash.
    pub lifetime_revenue: Balance,
    /// Reputation 0-100, from [`ProviderStats::reputation`]. Carried here so
    /// clients never re-implement the formula.
    ///
    /// [`ProviderStats::reputation`]: crate::ProviderStats::reputation
    pub reputation: u8,
}

/// Bucket information returned by runtime API.
#[derive(Clone, PartialEq, Eq, Encode, Decode, TypeInfo, Debug)]
#[cfg_attr(feature = "std", derive(serde::Serialize, serde::Deserialize))]
pub struct BucketResponse<AccountId, BlockNumber> {
    /// The bucket.
    pub bucket_id: BucketId,
    /// Number of members.
    pub member_count: u32,
    /// Number of members with role `Admin`.
    pub admin_count: u32,
    /// Set once the bucket is frozen: the sequence it is append-only from.
    pub frozen_start_seq: Option<u64>,
    /// Primary-provider signatures a checkpoint needs.
    pub min_providers: u32,
    /// Primary providers.
    pub primary_providers: Vec<AccountId>,
    /// Current canonical checkpoint, if any.
    pub snapshot: Option<BucketSnapshot<BlockNumber>>,
    /// Checkpoints made so far.
    pub total_snapshots: u32,
    /// Who may read the bucket.
    pub visibility: Visibility,
}

/// Storage agreement information.
#[derive(Clone, PartialEq, Eq, Encode, Decode, TypeInfo, Debug)]
#[cfg_attr(feature = "std", derive(serde::Serialize, serde::Deserialize))]
pub struct AgreementResponse<AccountId, Balance, BlockNumber> {
    /// The bucket.
    pub bucket_id: BucketId,
    /// Id of the agreement, unique within the bucket. Commitments and
    /// `challenge_offchain` name it.
    pub agreement_id: AgreementId,
    /// Agreement owner.
    pub owner: AccountId,
    /// Provider holding the agreement.
    pub provider: AccountId,
    /// Quota in bytes.
    pub max_bytes: u64,
    /// Escrow still held for this agreement.
    pub payment_locked: Balance,
    /// Price locked at creation or last extension.
    pub price_per_byte: Balance,
    /// Anchor block the agreement expires at.
    pub expires_at: BlockNumber,
    /// Whether the provider refuses extensions.
    pub extensions_blocked: bool,
    /// Primary or replica, with the replica's sync state.
    pub role: ProviderRole<Balance, BlockNumber>,
    /// Anchor block at which the current payment period started: agreement
    /// creation, or the last extension or top-up.
    pub started_at: BlockNumber,
}

/// Upper bound on the agreements of the provider in one
/// `claimable_agreements` page, so a caller-supplied `limit` cannot ask for
/// an unbounded page.
pub const MAX_CLAIMABLE_AGREEMENTS_PAGE: u32 = 256;

/// Challenge information.
#[derive(Clone, PartialEq, Eq, Encode, Decode, TypeInfo, Debug)]
#[cfg_attr(feature = "std", derive(serde::Serialize, serde::Deserialize))]
pub struct ChallengeResponse<AccountId, Balance, BlockNumber> {
    /// Bucket holding the challenged data.
    pub bucket_id: BucketId,
    /// The challenged provider.
    pub provider: AccountId,
    /// The challenger.
    pub challenger: AccountId,
    /// Commitment the provider must prove against; its `leaf_count` binds the
    /// proof to `target.leaf_index`.
    pub commitment: Commitment,
    /// Challenged leaf and chunk.
    pub target: ChunkLocation,
    /// Anchor block the response is due by.
    pub deadline: BlockNumber,
    /// Stable per-deadline index, forming `ChallengeId { deadline, index }`.
    pub index: u16,
    /// Deposit the challenger locked.
    pub deposit: Balance,
    /// Challenger tier snapshotted at creation (member/agreement owner).
    pub authorized: bool,
}

sp_api::decl_runtime_apis! {
    /// Runtime API for the storage provider pallet.
    #[api_version(2)]
    pub trait StorageProviderApi<AccountId, BlockNumber, Balance>
    where
        AccountId: Encode + Decode,
        BlockNumber: Encode + Decode,
        Balance: Encode + Decode,
    {
        /// Get provider information.
        fn provider_info(provider: AccountId) -> Option<ProviderInfoResponse<Balance, BlockNumber>>;

        /// Get all registered providers (paginated).
        fn providers(offset: u32, limit: u32) -> Vec<(AccountId, ProviderInfoResponse<Balance, BlockNumber>)>;

        /// Get bucket information.
        fn bucket_info(bucket_id: BucketId) -> Option<BucketResponse<AccountId, BlockNumber>>;

        /// A bucket's members and roles, at most `limit`, in `BucketMembers`
        /// key order, starting after `start_after`. For the next page, pass
        /// the last account of this page as `start_after`. A page with fewer
        /// than `limit` members is the last page.
        fn bucket_members(
            bucket_id: BucketId,
            start_after: Option<AccountId>,
            limit: u32,
        ) -> Vec<(AccountId, Role)>;

        /// Get all bucket IDs (paginated).
        fn bucket_ids(offset: u32, limit: u32) -> Vec<BucketId>;

        /// Get all providers of a bucket.
        fn bucket_providers(bucket_id: BucketId) -> Vec<AccountId>;

        /// Get agreement information.
        fn agreement_info(bucket_id: BucketId, provider: AccountId) -> Option<AgreementResponse<AccountId, Balance, BlockNumber>>;

        /// Get all agreements for a bucket.
        fn bucket_agreements(bucket_id: BucketId) -> Vec<AgreementResponse<AccountId, Balance, BlockNumber>>;

        /// Get all agreements for a provider.
        fn provider_agreements(provider: AccountId) -> Vec<AgreementResponse<AccountId, Balance, BlockNumber>>;

        /// Get one page of the buckets whose agreement the provider can claim
        /// now with `claim_expired_agreement`: the owner's settlement window
        /// has passed.
        ///
        /// The call reads at most `limit` agreements of the provider, starting
        /// after the bucket `start_after`, and returns the claimable ones. The
        /// second value is the `start_after` of the next page, `None` after
        /// the last page. A page can be empty before the last page. `limit`
        /// is clamped to `1..=`[`MAX_CLAIMABLE_AGREEMENTS_PAGE`].
        fn claimable_agreements(
            provider: AccountId,
            start_after: Option<BucketId>,
            limit: u32,
        ) -> (Vec<BucketId>, Option<BucketId>);

        /// Get challenges expiring at a specific deadline. `block` is an anchor
        /// block (see `current_anchor_block`), not a parachain height.
        fn challenges_at(block: BlockNumber) -> Vec<ChallengeResponse<AccountId, Balance, BlockNumber>>;

        /// Get all challenges for a specific bucket.
        fn bucket_challenges(bucket_id: BucketId) -> Vec<ChallengeResponse<AccountId, Balance, BlockNumber>>;

        /// Challenges targeting a provider that it can still answer; expired
        /// ones are omitted.
        fn provider_challenges(provider: AccountId) -> Vec<ChallengeResponse<AccountId, Balance, BlockNumber>>;

        /// Get all challenges created by a specific challenger.
        fn challenger_challenges(challenger: AccountId) -> Vec<ChallengeResponse<AccountId, Balance, BlockNumber>>;

        /// The anchor block every on-chain duration (timeouts, expiries,
        /// `valid_until`, nonce age) is measured against. Off-chain actors read
        /// this instead of a specific storage item so they need not know whether
        /// the anchor is a relay, parachain, or other block number.
        fn current_anchor_block() -> BlockNumber;

        /// Milliseconds per anchor block. Pairs with `current_anchor_block` so
        /// off-chain consumers can humanize anchor-denominated durations
        /// without knowing which clock the pallet measures them on.
        fn anchor_block_time_millis() -> u64;
    }
}
