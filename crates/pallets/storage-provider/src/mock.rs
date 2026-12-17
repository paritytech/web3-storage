// SPDX-License-Identifier: Apache-2.0

//! Mock runtime for testing the storage provider pallet.

use crate as pallet_storage_provider;
use frame_support::{
    derive_impl, parameter_types,
    traits::{
        fungible::HoldConsideration, ConstU16, ConstU32, ConstU64, Hooks, LinearStoragePrice,
    },
};
use sp_core::{Get, H256};
use sp_runtime::{
    traits::{BlakeTwo256, IdentityLookup},
    BuildStorage,
};
use storage_primitives::BucketTarget;

type Block = frame_system::mocking::MockBlock<Test>;

frame_support::construct_runtime!(
    pub enum Test {
        System: frame_system,
        Balances: pallet_balances,
        StorageProvider: pallet_storage_provider,
    }
);

#[derive_impl(frame_system::config_preludes::TestDefaultConfig)]
impl frame_system::Config for Test {
    type BaseCallFilter = frame_support::traits::Everything;
    type BlockWeights = ();
    type BlockLength = ();
    type DbWeight = ();
    type RuntimeOrigin = RuntimeOrigin;
    type RuntimeCall = RuntimeCall;
    type Nonce = u64;
    type Hash = H256;
    type Hashing = BlakeTwo256;
    type AccountId = u64;
    type Lookup = IdentityLookup<Self::AccountId>;
    type Block = Block;
    type RuntimeEvent = RuntimeEvent;
    type BlockHashCount = ConstU64<250>;
    type Version = ();
    type PalletInfo = PalletInfo;
    type AccountData = pallet_balances::AccountData<u64>;
    type OnNewAccount = ();
    type OnKilledAccount = StorageProvider;
    type SystemWeightInfo = ();
    type SS58Prefix = ();
    type OnSetCode = ();
    type MaxConsumers = ConstU32<16>;
}

impl pallet_balances::Config for Test {
    type MaxLocks = ConstU32<50>;
    type MaxReserves = ();
    type ReserveIdentifier = [u8; 8];
    type Balance = u64;
    type RuntimeEvent = RuntimeEvent;
    type DustRemoval = ();
    type ExistentialDeposit = ConstU64<1>;
    type AccountStore = System;
    type WeightInfo = ();
    type RuntimeHoldReason = RuntimeHoldReason;
    type RuntimeFreezeReason = ();
    type DoneSlashHandler = ();
}

// Treasury account for testing
pub struct TestTreasury;
impl frame_support::traits::Get<u64> for TestTreasury {
    fn get() -> u64 {
        999 // Treasury is account 999 in tests
    }
}

parameter_types! {
    pub const StorageDepositReason: RuntimeHoldReason =
        RuntimeHoldReason::StorageProvider(pallet_storage_provider::HoldReason::StorageDeposit);
    /// A static so a test can change it while a challenge is open.
    pub static ChallengeTimeout: u64 = 100;
    pub static SettlementTimeout: u64 = 50;
}

impl pallet_storage_provider::Config for Test {
    type Currency = Balances;
    type RuntimeHoldReason = RuntimeHoldReason;
    type Treasury = TestTreasury;
    // Every record costs exactly 10, so hold assertions in tests are exact.
    type StorageDeposit = HoldConsideration<
        u64,
        Balances,
        StorageDepositReason,
        LinearStoragePrice<ConstU64<10>, ConstU64<0>, u64>,
    >;
    type MinStakePerByte = ConstU64<1>; // 1 unit per byte
    type MaxMultiaddrLength = ConstU32<128>;
    type MaxMembers = ConstU32<100>;
    type MaxPrimaryProviders = ConstU32<5>;
    type MinProviderStake = ConstU64<100>;
    type MaxChunkSize = ConstU32<{ storage_primitives::DEFAULT_CHUNK_SIZE }>;
    type ChallengeTimeout = ChallengeTimeout;
    type ChallengeDeposit = ConstU64<100>; // same value as pre-fix hardcoded constant — keeps existing tests' math intact
    type SettlementTimeout = SettlementTimeout;
    type RequestTimeout = ConstU64<50>;
    type MaxBucketsPerMember = ConstU32<100>;
    // Must be > ChallengeTimeout (100) per the pallet's `integrity_test`.
    // 150 gives headroom beyond that; small enough that tests can advance
    // past the period quickly.
    // Small cap so the cap-enforcement test can hit it without creating
    // thousands of challenges.
    type MaxChallengesPerDeadline = ConstU16<5>;
    type BlockNumberProvider = System;
    type AnchorBlockTimeMillis = ConstU64<6000>;
    type WeightInfo = ();
}

/// Build test externalities with default balances.
pub fn new_test_ext() -> sp_io::TestExternalities {
    let mut t = frame_system::GenesisConfig::<Test>::default()
        .build_storage()
        .unwrap();

    pallet_balances::GenesisConfig::<Test> {
        balances: vec![
            (1, 10_000),
            (2, 10_000),
            (3, 10_000),
            (4, 10_000),
            (5, 10_000),
            (6, 10_000),
            (7, 10_000),
            (8, 10_000),
        ],
        dev_accounts: None,
    }
    .assimilate_storage(&mut t)
    .unwrap();

    let mut ext: sp_io::TestExternalities = t.into();
    // Required by the benchmark test suite, which signs terms and
    // checkpoints through `sr25519_generate`/`sr25519_sign` host functions.
    ext.register_extension(sp_keystore::KeystoreExt::new(
        sp_keystore::testing::MemoryKeystore::new(),
    ));
    ext
}

/// Build test externalities with custom balances and genesis providers.
pub fn new_test_ext_with_genesis(
    balances: Vec<(u64, u64)>,
    providers: Vec<crate::GenesisProvider<Test>>,
    buckets: Vec<(u64, u32)>,
) -> sp_io::TestExternalities {
    let mut t = frame_system::GenesisConfig::<Test>::default()
        .build_storage()
        .unwrap();

    pallet_balances::GenesisConfig::<Test> {
        balances,
        dev_accounts: None,
    }
    .assimilate_storage(&mut t)
    .unwrap();

    pallet_storage_provider::GenesisConfig::<Test> { buckets, providers }
        .assimilate_storage(&mut t)
        .unwrap();

    t.into()
}

/// Run to a specific block number, calling the System hooks.
pub fn run_to_block(n: u64) {
    while System::block_number() < n {
        let current = System::block_number();
        <System as Hooks<u64>>::on_finalize(current);
        System::set_block_number(current + 1);
        <System as Hooks<u64>>::on_initialize(current + 1);
    }
}

/// Helper: create a test public key (32 bytes).
pub fn test_public_key() -> frame_support::BoundedVec<u8, frame_support::traits::ConstU32<64>> {
    vec![1u8; 32].try_into().unwrap()
}

/// Helper: register a provider with default settings and given stake.
pub fn register_provider(who: u64, stake: u64) {
    use frame_support::assert_ok;
    let multiaddr = b"/ip4/127.0.0.1/tcp/3000".to_vec();
    assert_ok!(StorageProvider::register_provider(
        RuntimeOrigin::signed(who),
        multiaddr.try_into().unwrap(),
        test_public_key(),
        stake
    ));
}

/// Helper: register a provider with custom settings.
pub fn register_provider_with_settings(
    who: u64,
    stake: u64,
    settings: crate::ProviderSettings<Test>,
) {
    use frame_support::assert_ok;
    register_provider(who, stake);
    assert_ok!(StorageProvider::update_provider_settings(
        RuntimeOrigin::signed(who),
        settings
    ));
}

/// Helper: deterministic keypair of any scheme for `provider`, stamped into
/// the provider's on-chain `public_key` so signatures verify.
pub fn provider_signer_with<P: sp_core::Pair>(provider: u64) -> P {
    use sp_core::crypto::ByteArray;
    let pair = P::from_seed_slice(&[provider as u8; 32]).expect("32-byte seed is valid");
    crate::Providers::<Test>::mutate(provider, |maybe_p| {
        if let Some(p) = maybe_p {
            p.public_key = pair.public().to_raw_vec().try_into().unwrap();
        }
    });
    pair
}

/// Helper: deterministic sr25519 keypair for `provider`, stamped into the
/// provider's on-chain `public_key` so terms signatures verify.
pub fn provider_signer(provider: u64) -> sp_core::sr25519::Pair {
    provider_signer_with(provider)
}

/// Helper: sign SCALE-encoded terms the way a provider quotes off-chain,
/// with any scheme whose signature converts into a `MultiSignature`
/// (`Eth`/`KeccakPair` has no such conversion — wrap it explicitly).
pub fn sign_terms_with<P: sp_core::Pair>(
    pair: &P,
    terms: &crate::AgreementTermsOf<Test>,
) -> sp_runtime::MultiSignature
where
    P::Signature: Into<sp_runtime::MultiSignature>,
{
    let hash = sp_io::hashing::blake2_256(&terms.signing_payload());
    pair.sign(&hash).into()
}

/// Helper: sign SCALE-encoded terms the way a provider quotes off-chain.
pub fn sign_terms(
    pair: &sp_core::sr25519::Pair,
    terms: &crate::AgreementTermsOf<Test>,
) -> sp_runtime::MultiSignature {
    sign_terms_with(pair, terms)
}

/// Helper: the id of `provider`'s agreement on `bucket_id`, or 0 if it has
/// none.
pub fn agreement_id_of(provider: u64, bucket_id: u64) -> storage_primitives::AgreementId {
    crate::StorageAgreements::<Test>::get(bucket_id, provider)
        .map(|agreement| agreement.agreement_id)
        .unwrap_or_default()
}

/// Helper: attest sync roots the way a replica does for
/// `confirm_replica_sync`: a signature over the `ReplicaSyncPayload` for the
/// provider's agreement on `bucket_id`, from the pair stamped as the
/// provider's registered key.
pub fn sign_sync_roots(
    provider: u64,
    bucket_id: u64,
    roots: &[Option<sp_core::H256>; 7],
) -> sp_runtime::MultiSignature {
    use codec::Encode;
    use sp_core::Pair as _;
    let payload = storage_primitives::ReplicaSyncPayload::new(
        crate::Pallet::<Test>::genesis_hash(),
        bucket_id,
        agreement_id_of(provider, bucket_id),
        *roots,
    );
    provider_signer(provider).sign(&payload.encode()).into()
}

/// Helper: `provider`'s signature over `commitment` under its agreement on
/// `bucket_id`.
pub fn sign_commitment_by(
    provider: u64,
    bucket_id: u64,
    commitment: storage_primitives::Commitment,
) -> sp_runtime::MultiSignature {
    sign_commitment_under(
        provider,
        bucket_id,
        agreement_id_of(provider, bucket_id),
        commitment,
    )
}

/// Helper: `provider`'s signature over `commitment` under `agreement_id` of
/// `bucket_id`.
pub fn sign_commitment_under(
    provider: u64,
    bucket_id: u64,
    agreement_id: storage_primitives::AgreementId,
    commitment: storage_primitives::Commitment,
) -> sp_runtime::MultiSignature {
    use codec::Encode;
    use sp_core::Pair as _;
    let payload = storage_primitives::CommitmentPayload::new(
        crate::Pallet::<Test>::genesis_hash(),
        bucket_id,
        agreement_id,
        commitment,
    );
    sp_runtime::MultiSignature::Sr25519(provider_signer(provider).sign(&payload.encode()))
}

/// Helper: primary terms
/// + at the owner's next expected nonce
/// + valid for the current RequestTimeout window.
pub fn primary_terms(
    owner: u64,
    bucket: BucketTarget,
    max_bytes: u64,
    duration: u64,
    price_per_byte: u64,
) -> crate::AgreementTermsOf<Test> {
    storage_primitives::AgreementTerms {
        owner,
        max_bytes,
        duration,
        price_per_byte,
        valid_until: frame_system::Pallet::<Test>::block_number()
            .saturating_add(<Test as pallet_storage_provider::Config>::RequestTimeout::get()),
        nonce: crate::AgreementNonces::<Test>::get(owner),
        bucket,
        replica_params: None,
    }
}

/// Helper: replica terms bound to `bucket_id`,
/// + valid for the current RequestTimeout window.
pub fn replica_terms(
    owner: u64,
    bucket_id: u64,
    max_bytes: u64,
    duration: u64,
    price_per_byte: u64,
    params: storage_primitives::ReplicaTerms<u64, u64>,
) -> crate::AgreementTermsOf<Test> {
    storage_primitives::AgreementTerms {
        owner,
        max_bytes,
        duration,
        price_per_byte,
        valid_until: frame_system::Pallet::<Test>::block_number()
            .saturating_add(<Test as pallet_storage_provider::Config>::RequestTimeout::get()),
        nonce: crate::AgreementNonces::<Test>::get(owner),
        bucket: BucketTarget::Existing(bucket_id),
        replica_params: Some(params),
    }
}

/// Helper: signed primary terms at the provider's current settings price.
pub fn signed_primary_terms(
    provider: u64,
    owner: u64,
    bucket: BucketTarget,
    max_bytes: u64,
    duration: u64,
) -> (crate::AgreementTermsOf<Test>, sp_runtime::MultiSignature) {
    let pair = provider_signer(provider);
    let price = crate::Providers::<Test>::get(provider)
        .map(|p| p.settings.price_per_byte)
        .unwrap_or(0);
    let terms = primary_terms(owner, bucket, max_bytes, duration, price);
    let sig = sign_terms(&pair, &terms);
    (terms, sig)
}

/// Helper: signed replica terms at the provider's current settings price.
pub fn signed_replica_terms(
    provider: u64,
    owner: u64,
    bucket_id: u64,
    max_bytes: u64,
    duration: u64,
    params: storage_primitives::ReplicaTerms<u64, u64>,
) -> (crate::AgreementTermsOf<Test>, sp_runtime::MultiSignature) {
    let pair = provider_signer(provider);
    let price = crate::Providers::<Test>::get(provider)
        .map(|p| p.settings.price_per_byte)
        .unwrap_or(0);
    let terms = replica_terms(owner, bucket_id, max_bytes, duration, price, params);
    let sig = sign_terms(&pair, &terms);
    (terms, sig)
}

/// Helper: create a bare bucket (no agreement). Returns bucket_id.
///
/// Public visibility: the existing suite exercises stranger challenges and
/// was written under pre-visibility (open) semantics. Private-bucket tests
/// create their buckets explicitly.
pub fn create_bucket(admin: u64, min_providers: u32) -> u64 {
    use frame_support::assert_ok;
    assert_ok!(StorageProvider::create_bucket(
        RuntimeOrigin::signed(admin),
        min_providers,
        storage_primitives::Visibility::Public,
    ));
    last_created_bucket_id()
}

/// Helper: signatures of `providers` over `commitment` for `bucket_id`, in
/// the form `checkpoint` and `extend_checkpoint` take. Stamps each
/// provider's [`provider_signer`] key on chain.
pub fn sign_commitment(
    bucket_id: u64,
    commitment: storage_primitives::Commitment,
    providers: &[u64],
) -> frame_support::BoundedVec<(u64, sp_runtime::MultiSignature), ConstU32<5>> {
    providers
        .iter()
        .map(|&p| (p, sign_commitment_by(p, bucket_id, commitment)))
        .collect::<Vec<_>>()
        .try_into()
        .expect("at most MaxPrimaryProviders signers")
}

/// Id of the bucket the previous call created.
fn last_created_bucket_id() -> u64 {
    crate::NextBucketId::<Test>::get() - 1
}

/// Helper: move an account's whole free balance to account 9 so that
/// `frame_system` reaps it.
pub fn reap(who: u64) {
    use frame_support::assert_ok;
    assert_ok!(Balances::transfer_allow_death(
        RuntimeOrigin::signed(who),
        9,
        Balances::free_balance(who)
    ));
    assert!(!System::account_exists(&who));
}

/// Helper: fund an account again after it was reaped.
pub fn refund(who: u64) {
    use frame_support::assert_ok;
    assert_ok!(Balances::transfer_allow_death(
        RuntimeOrigin::signed(9),
        who,
        1_000
    ));
}

/// Helper: redeem signed primary terms, creating the bucket together with
/// its Primary agreement. Returns bucket_id.
pub fn setup_agreement(provider: u64, client: u64, max_bytes: u64, duration: u64) -> u64 {
    use frame_support::assert_ok;
    let (terms, sig) =
        signed_primary_terms(provider, client, BucketTarget::New, max_bytes, duration);
    assert_ok!(StorageProvider::create_bucket_with_primary(
        RuntimeOrigin::signed(client),
        provider,
        terms,
        sig,
        // Public: preserves the open (pre-visibility) semantics the existing
        // suite was written under; Private-bucket tests opt in explicitly.
        storage_primitives::Visibility::Public,
    ));
    last_created_bucket_id()
}

/// Helper: redeem signed replica terms against an existing bucket.
pub fn setup_replica_agreement(
    provider: u64,
    client: u64,
    bucket_id: u64,
    max_bytes: u64,
    duration: u64,
    params: storage_primitives::ReplicaTerms<u64, u64>,
) {
    use frame_support::assert_ok;
    let (terms, sig) =
        signed_replica_terms(provider, client, bucket_id, max_bytes, duration, params);
    assert_ok!(StorageProvider::add_replica_provider(
        RuntimeOrigin::signed(client),
        bucket_id,
        provider,
        terms,
        sig
    ));
}

/// Helper: redeem signed primary terms against an existing bucket.
pub fn setup_added_primary(
    provider: u64,
    admin: u64,
    bucket_id: u64,
    max_bytes: u64,
    duration: u64,
) {
    use frame_support::assert_ok;
    let (terms, sig) = signed_primary_terms(
        provider,
        admin,
        BucketTarget::Existing(bucket_id),
        max_bytes,
        duration,
    );
    assert_ok!(StorageProvider::add_primary_provider(
        RuntimeOrigin::signed(admin),
        bucket_id,
        provider,
        terms,
        sig
    ));
}

/// The commitment over the first `leaf_count` leaves of a test MMR at
/// `start_seq`. Its root is real, so an append to it has a consistency proof
/// ([`append_proof`]).
pub fn mmr_commitment(start_seq: u64, leaf_count: u64) -> storage_primitives::Commitment {
    storage_primitives::Commitment {
        mmr_root: storage_primitives::mmr::root(&test_leaves(leaf_count)).unwrap(),
        start_seq,
        leaf_count,
    }
}

/// The proof that the MMR of `mmr_commitment(_, prev)` is a prefix of the MMR
/// of `mmr_commitment(_, new)`.
pub fn append_proof(prev: u64, new: u64) -> storage_primitives::MmrConsistencyProof {
    storage_primitives::mmr::consistency_proof(&test_leaves(new), prev)
        .unwrap()
        .expect("0 < prev < new")
}

fn test_leaves(count: u64) -> Vec<storage_primitives::MmrLeaf> {
    (0..count)
        .map(|i| storage_primitives::MmrLeaf {
            leaf_version: storage_primitives::LEAF_VERSION,
            data_root: H256::from_low_u64_be(i + 1),
            data_size: i + 1,
        })
        .collect()
}

/// Helper: register providers 2 and 3, open a primary agreement for 2 with
/// admin 1 and checkpoint the bucket with 2's signature. Provider 3 is free
/// for `setup_added_primary`.
pub fn setup_signed_checkpoint() -> (u64, storage_primitives::Commitment) {
    use frame_support::assert_ok;
    run_to_block(1);
    register_provider(2, 200);
    register_provider(3, 200);
    let bucket_id = setup_agreement(2, 1, 50, 100);
    let commitment = storage_primitives::Commitment {
        mmr_root: H256::repeat_byte(0xAB),
        start_seq: 0,
        leaf_count: 10,
    };
    assert_ok!(StorageProvider::checkpoint(
        RuntimeOrigin::signed(1),
        bucket_id,
        commitment,
        None,
        sign_commitment(bucket_id, commitment, &[2]),
    ));
    (bucket_id, commitment)
}
