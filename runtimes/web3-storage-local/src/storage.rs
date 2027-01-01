// SPDX-License-Identifier: GPL-3.0-only

//! Storage configuration

use frame_support::{
    parameter_types,
    traits::{
        fungible::HoldConsideration, tokens::imbalance::ResolveTo, ConstU32, LinearStoragePrice,
    },
    PalletId,
};
use sp_runtime::{traits::AccountIdConversion, Permill};

use crate::{
    constants::{
        consensus::RELAY_CHAIN_SLOT_DURATION_MILLIS,
        currency::{MICROUNIT, UNIT},
        relay_time::RC_HOURS,
    },
    AccountId, Balance, Balances, BlockNumber, Runtime, RuntimeHoldReason,
};

// Every duration below is measured in RELAY chain blocks (6s), not parachain
// blocks: the storage pallet reads its clock from
// `cumulus_pallet_parachain_system::RelaychainDataProvider`, so these keep
// their wall-clock meaning when the parachain block time changes.
parameter_types! {
    pub const MinProviderStake: Balance = 1_000 * UNIT;  // 1000 tokens minimum stake
    pub const ChallengeTimeout: BlockNumber = 48 * RC_HOURS;  // 48 hours to respond
    // Held from the challenger when opening a challenge: 10 tokens.
    pub const ChallengeDeposit: Balance = 10 * UNIT;
    // Storage-backed: sudo can change it with `System.set_storage`. The
    // declared value is the default.
    pub storage SettlementTimeout: BlockNumber = 48 * RC_HOURS;
    pub const RequestTimeout: BlockNumber = 6 * RC_HOURS;
    // 1 token (1e12) per 1 GB (1e9 bytes) = 1000 per byte
    pub const MinStakePerByte: Balance = 1_000;
    /// Caps the challenges sharing one deadline (relay block); bounds the
    /// per-deadline index allocator. Generous: only challenges created while
    /// the chain sits on the same relay parent share a deadline.
    pub const MaxChallengesPerDeadline: u16 = 1_000;
    /// Storage deposit per record: a base per item plus a price per encoded
    /// byte, the rates the contracts pallet charges (`revive.rs`).
    pub const StorageDepositBase: Balance = UNIT / 10;
    pub const StorageDepositPerByte: Balance = MICROUNIT;
    pub const StorageDepositReason: RuntimeHoldReason =
        RuntimeHoldReason::StorageProvider(pallet_storage_provider::HoldReason::StorageDeposit);
    /// One anchor block = one relay slot: `BlockNumberProvider` below reads
    /// the relay chain.
    pub const AnchorBlockTimeMillis: u64 = RELAY_CHAIN_SLOT_DURATION_MILLIS as u64;
}

parameter_types! {
    /// Account that receives slashed stake, burned payments and burn
    /// premiums. Derived from a well-known `PalletId`. In production this
    /// would be backed by a proper treasury pallet.
    pub TreasuryAccount: AccountId = PalletId(*b"py/trsry").into_account_truncating();
    /// Share of a burned payment that the caller of `end_agreement` pays on
    /// top.
    pub const BurnPremium: Permill = Permill::from_percent(10);
}

// --------------------------------
// Storage Provider Pallet Config
// --------------------------------

impl pallet_storage_provider::Config for Runtime {
    type Currency = Balances;
    type RuntimeHoldReason = RuntimeHoldReason;
    type OnSlash = ResolveTo<TreasuryAccount, Balances>;
    type OnBurn = ResolveTo<TreasuryAccount, Balances>;
    type BurnPremium = BurnPremium;
    type StorageDeposit = HoldConsideration<
        AccountId,
        Balances,
        StorageDepositReason,
        LinearStoragePrice<StorageDepositBase, StorageDepositPerByte, Balance>,
    >;
    type MinStakePerByte = MinStakePerByte;
    type MaxMultiaddrLength = ConstU32<128>;
    type MaxMembers = ConstU32<1000>;
    // DRIFT-046: the design names this constant `MaxPrimarySlots`. The paseo runtime has the
    // same name as here. Proposal: rename in the code.
    type MaxPrimaryProviders = ConstU32<8>;
    type MinProviderStake = MinProviderStake;
    type MaxChunkSize = ConstU32<{ storage_primitives::DEFAULT_CHUNK_SIZE }>;
    type ChallengeTimeout = ChallengeTimeout;
    type ChallengeDeposit = ChallengeDeposit;
    type SettlementTimeout = SettlementTimeout;
    type RequestTimeout = RequestTimeout;
    type MaxBucketsPerMember = ConstU32<1000>;
    type MaxChallengesPerDeadline = MaxChallengesPerDeadline;
    type BlockNumberProvider = cumulus_pallet_parachain_system::RelaychainDataProvider<Runtime>;
    type AnchorBlockTimeMillis = AnchorBlockTimeMillis;
    type WeightInfo = crate::weights::pallet_storage_provider::WeightInfo<Runtime>;
}
