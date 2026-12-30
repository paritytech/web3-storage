// SPDX-License-Identifier: Apache-2.0

//! Benchmarking setup for pallet-storage-provider.
//!

use super::{Pallet as StorageProvider, *};
use frame_benchmarking::v2::*;
use frame_support::{
    dispatch::{DispatchInfo, PostDispatchInfo},
    pallet_prelude::*,
    traits::{fungible::Mutate, Consideration, IsSubType},
};
use frame_system::{Pallet as System, RawOrigin};
use sp_core::H256;
use sp_runtime::traits::{
    AsSystemOriginSigner, Bounded, DispatchTransaction, Dispatchable, SaturatedConversion,
};
use sp_runtime::Saturating;
use storage_primitives::{
    AgreementId, AgreementTerms, BucketId, BucketTarget, ChunkLocation, Commitment, ReplicaTerms,
    Role, Visibility,
};

const SEED: u32 = 0;

/// Advance the clock the pallet logic reads. `System` and the configured
/// [`Config::BlockNumberProvider`] are distinct clocks in a real runtime, so
/// benchmarks must advance both.
fn set_block_number<T: Config>(n: BlockNumberFor<T>) {
    use sp_runtime::traits::BlockNumberProvider;
    System::<T>::set_block_number(n);
    T::BlockNumberProvider::set_block_number(n);
}

/// Key type used by the benchmarking keystore for provider signing material.
const KEY_TYPE: sp_core::crypto::KeyTypeId = sp_core::crypto::KeyTypeId(*b"bnch");

/// What every benchmark account is funded with, here and in the pallets that
/// build on this one.
///
/// Not `max_value() / 2`: `set_balance` actually mints, so funding a handful of
/// accounts that way overflows `TotalIssuance` and the later ones silently end
/// up broke. This is still far more than any benchmark can spend, and every
/// other "effectively unbounded" amount is derived from it so the two cannot
/// drift apart.
pub fn funding<T: Config>() -> BalanceOf<T> {
    BalanceOf::<T>::max_value() / 1_000_000u32.into()
}

fn funded_account<T: Config>(name: &'static str, index: u32) -> T::AccountId {
    let account: T::AccountId = account(name, index, SEED);
    let _ = T::Currency::set_balance(&account, funding::<T>());
    account
}

fn create_provider<T: Config>(index: u32) -> T::AccountId {
    let provider = funded_account::<T>("provider", index);
    let multiaddr = b"/ip4/127.0.0.1/tcp/3000".to_vec();
    let public_key = [0u8; 32].to_vec();
    // Stake must cover max_capacity (1_000_000_000) * MinStakePerByte, not just MinProviderStake
    let capacity_stake: BalanceOf<T> = (1_000_000_000u64).saturated_into();
    let required_for_capacity = T::MinStakePerByte::get() * capacity_stake;
    let stake = T::MinProviderStake::get().max(required_for_capacity);

    let _ = Pallet::<T>::register_provider(
        RawOrigin::Signed(provider.clone()).into(),
        multiaddr.try_into().unwrap(),
        public_key.try_into().unwrap(),
        stake,
    );

    // Enable provider for agreements
    let _ = Pallet::<T>::update_provider_settings(
        RawOrigin::Signed(provider.clone()).into(),
        ProviderSettings {
            min_duration: 1u32.into(),
            max_duration: 1000u32.into(),
            price_per_byte: 1u32.into(),
            accepting_primary: true,
            replica_sync_price: Some(1000u32.into()),
            accepting_extensions: true,
            max_capacity: 1_000_000_000,
            min_agreement_bytes: 0,
        },
    );

    provider
}

fn setup_bucket<T: Config>(admin: &T::AccountId) -> BucketId {
    Pallet::<T>::create_bucket_internal(admin, 1, Visibility::Private)
        .expect("create_bucket_internal succeeds")
}

/// Build primary [`AgreementTerms`] suitable for a benchmark agreement, at
/// the owner's next expected nonce.
fn build_primary_terms<T: Config>(
    owner: &T::AccountId,
    bucket: BucketTarget,
    max_bytes: u64,
    duration: BlockNumberFor<T>,
) -> AgreementTermsOf<T> {
    AgreementTerms {
        owner: owner.clone(),
        max_bytes,
        duration,
        price_per_byte: 1u32.into(),
        valid_until: StorageProvider::<T>::current_anchor_block()
            .saturating_add(T::RequestTimeout::get()),
        nonce: AgreementNonces::<T>::get(owner),
        bucket,
        replica_params: None,
    }
}

/// Build replica [`AgreementTerms`] suitable for a benchmark agreement, at
/// the owner's next expected nonce.
fn build_replica_terms<T: Config>(
    owner: &T::AccountId,
    bucket_id: BucketId,
    max_bytes: u64,
    duration: BlockNumberFor<T>,
) -> AgreementTermsOf<T> {
    AgreementTerms {
        owner: owner.clone(),
        max_bytes,
        duration,
        price_per_byte: 1u32.into(),
        valid_until: StorageProvider::<T>::current_anchor_block()
            .saturating_add(T::RequestTimeout::get()),
        nonce: AgreementNonces::<T>::get(owner),
        bucket: BucketTarget::Existing(bucket_id),
        replica_params: Some(ReplicaTerms {
            sync_balance: funding::<T>() / 20u32.into(),
            min_sync_interval: 10u32.into(),
            sync_price: 10u32.into(),
        }),
    }
}

/// Sign SCALE-encoded terms with the provider's sr25519 keystore key.
fn sign_terms<T: Config>(
    public_key: &sp_core::sr25519::Public,
    terms: &AgreementTermsOf<T>,
) -> sp_runtime::MultiSignature {
    let hash = sp_io::hashing::blake2_256(&terms.signing_payload());
    let sig = sp_io::crypto::sr25519_sign(KEY_TYPE, public_key, &hash)
        .expect("benchmarking keystore signs with a key it generated");
    sp_runtime::MultiSignature::Sr25519(sig)
}

/// Open a primary agreement for the provider, atomically creating the bucket.
fn setup_primary_agreement<T: Config>(
    admin: &T::AccountId,
    provider: &T::AccountId,
    provider_index: u32,
) -> BucketId {
    let key = register_sr25519_key::<T>(provider, KEY_TYPE, provider_index);
    let terms = build_primary_terms::<T>(admin, BucketTarget::New, 1_000_000u64, 100u32.into());
    let sig = sign_terms::<T>(&key, &terms);
    Pallet::<T>::create_bucket_with_primary_internal(
        admin,
        provider,
        terms,
        &sig,
        Visibility::Private,
    )
    .expect("create_bucket_with_primary_internal succeeds")
}

/// Open a replica agreement against an existing bucket.
///
/// Generates an sr25519 key for the replica provider, signs replica terms,
/// and calls `add_replica_provider_internal`.
fn setup_replica_agreement<T: Config>(
    admin: &T::AccountId,
    bucket_id: BucketId,
    replica: &T::AccountId,
    replica_index: u32,
) -> sp_core::sr25519::Public {
    let key = register_sr25519_key::<T>(replica, KEY_TYPE, replica_index);
    let terms = build_replica_terms::<T>(admin, bucket_id, 1_000_000u64, 100u32.into());
    let sig = sign_terms::<T>(&key, &terms);
    Pallet::<T>::add_replica_provider_internal(admin, bucket_id, replica, terms, &sig)
        .expect("add_replica_provider_internal succeeds");
    key
}

/// The id of `provider`'s agreement on `bucket_id`.
fn agreement_id_of<T: Config>(bucket_id: BucketId, provider: &T::AccountId) -> AgreementId {
    StorageAgreements::<T>::get(bucket_id, provider)
        .expect("the benchmark opened this agreement")
        .agreement_id
}

/// The SCALE-encoded `CommitmentPayload` for `commitment` under `provider`'s
/// agreement on `bucket_id`.
fn commitment_payload<T: Config>(
    bucket_id: BucketId,
    provider: &T::AccountId,
    commitment: Commitment,
) -> alloc::vec::Vec<u8> {
    codec::Encode::encode(&storage_primitives::CommitmentPayload::new(
        Pallet::<T>::genesis_hash(),
        bucket_id,
        agreement_id_of::<T>(bucket_id, provider),
        commitment,
    ))
}

/// Attest sync roots for `confirm_replica_sync` with the replica's keystore
/// key: a signature over the `ReplicaSyncPayload` for `replica`'s agreement
/// on `bucket_id`.
fn sign_sync_roots<T: Config>(
    key: &sp_core::sr25519::Public,
    bucket_id: BucketId,
    replica: &T::AccountId,
    roots: &[Option<H256>; 7],
) -> sp_runtime::MultiSignature {
    let payload = storage_primitives::ReplicaSyncPayload::new(
        Pallet::<T>::genesis_hash(),
        bucket_id,
        agreement_id_of::<T>(bucket_id, replica),
        *roots,
    );
    let sig = sp_io::crypto::sr25519_sign(KEY_TYPE, key, &codec::Encode::encode(&payload))
        .expect("benchmarking keystore signs with a key it generated");
    sp_runtime::MultiSignature::Sr25519(sig)
}

/// Direct-storage helper: register `provider` as a primary on an existing
/// bucket without a provider-signed quote.
///
/// The checkpoint benchmarks need *N* primaries on the *same* bucket to
/// exercise worst-case signature verification. `add_primary_provider` would
/// need a signed quote per provider, so this helper writes the agreement and
/// the primary entry directly.
fn add_primary_to_bucket<T: Config>(
    admin: &T::AccountId,
    provider: &T::AccountId,
    bucket_id: BucketId,
    max_bytes: u64,
) {
    let anchor_block = StorageProvider::<T>::current_anchor_block();
    let duration: BlockNumberFor<T> = 100u32.into();
    let expires_at = anchor_block.saturating_add(duration);

    let mut agreement_id = AgreementId::default();
    Buckets::<T>::mutate(bucket_id, |maybe| {
        if let Some(b) = maybe {
            b.primary_providers
                .try_push(provider.clone())
                .expect("bucket has room for another primary");
            if let Some(snapshot) = b.snapshot.as_mut() {
                snapshot.primary_signers.push(false);
            }
            agreement_id = b.next_agreement_id;
            b.next_agreement_id = AgreementId(agreement_id.0 + 1);
        }
    });

    let agreement = StorageAgreement::<T> {
        agreement_id,
        owner: admin.clone(),
        max_bytes,
        payment_locked: 0u32.into(),
        price_per_byte: 1u32.into(),
        expires_at,
        extensions_blocked: false,
        role: ProviderRole::Primary,
        started_at: anchor_block,
        depositor: admin.clone(),
        deposit: T::StorageDeposit::new(admin, StorageProvider::<T>::agreement_footprint())
            .expect("benchmark admin cannot fund the agreement deposit"),
    };
    StorageAgreements::<T>::insert(bucket_id, provider, agreement);
    StorageProvider::<T>::add_agreement_owner(bucket_id, admin);

    Providers::<T>::mutate(provider, |maybe| {
        if let Some(p) = maybe {
            p.committed_bytes = p.committed_bytes.saturating_add(max_bytes);
            p.stats.agreements_total = p.stats.agreements_total.saturating_add(1);
        }
    });
}

/// Insert a single challenge at `deadline = 200` and return its `ChallengeId`.
/// Its kind is `Offchain`, which every response can answer.
fn insert_challenge<T: Config>(
    bucket_id: BucketId,
    provider: &T::AccountId,
    challenger: &T::AccountId,
    commitment: Commitment,
    target: ChunkLocation,
) -> ChallengeId<BlockNumberFor<T>> {
    let deadline: BlockNumberFor<T> = 200u32.into();
    let challenge = Challenge::<T> {
        bucket_id,
        provider: provider.clone(),
        challenger: challenger.clone(),
        agreement_id: agreement_id_of::<T>(bucket_id, provider),
        commitment,
        kind: ChallengeKind::Offchain,
        target,
        deposit: 100u32.into(),
        authorized: true,
        created_at: deadline.saturating_sub(T::ChallengeTimeout::get()),
    };
    Challenges::<T>::insert(deadline, 0u16, challenge);
    ChallengeId { deadline, index: 0 }
}

/// The largest MMR proof `verify_mmr_proof` accepts, for `leaf` at index 0 of
/// an MMR with `u64::MAX / 2` leaves: 63 peaks, the leaf in the height-62
/// peak, so 62 siblings and one item for the bagged peaks to its right. The
/// proof is synthetic: the returned commitment's root is computed from it, so
/// verification succeeds without 2^63 leaves.
fn worst_case_mmr_proof(
    leaf: storage_primitives::MmrLeaf,
) -> (Commitment, storage_primitives::MmrProof) {
    let leaf_hash = storage_primitives::hash_leaf(&codec::Encode::encode(&leaf));
    let mut items: alloc::vec::Vec<H256> = (1..=62u8).map(H256::repeat_byte).collect();
    let mut peak = leaf_hash;
    for sibling in &items {
        peak = storage_primitives::hash_children(peak, *sibling);
    }
    let right_peaks = H256::repeat_byte(0xFF);
    items.push(right_peaks);
    let commitment = Commitment {
        mmr_root: storage_primitives::bag_peaks(&[peak, right_peaks]),
        start_seq: 0,
        leaf_count: u64::MAX / 2,
    };
    (commitment, storage_primitives::MmrProof { leaf, items })
}

/// Register an sr25519 keypair for a provider and return the public key.
///
/// Overwrites the provider's stored public_key so `verify_signature` uses the
/// sr25519 key instead of the zeroed placeholder set by `create_provider`.
fn register_sr25519_key<T: Config>(
    provider: &T::AccountId,
    key_type: sp_core::crypto::KeyTypeId,
    index: u32,
) -> sp_core::sr25519::Public {
    let seed = alloc::format!("//BenchProvider{index}");
    let public_key = sp_io::crypto::sr25519_generate(key_type, Some(seed.into_bytes()));
    Providers::<T>::mutate(provider, |maybe_p| {
        if let Some(p) = maybe_p {
            p.public_key = public_key.0.to_vec().try_into().unwrap();
        }
    });
    public_key
}

/// Checkpoint `commitment` on `bucket_id`, signed by its primary `provider`,
/// whose key [`setup_primary_agreement`] registered under `provider_index`.
fn checkpoint_signed_by<T: Config>(
    admin: &T::AccountId,
    bucket_id: BucketId,
    provider: &T::AccountId,
    provider_index: u32,
    commitment: Commitment,
) {
    let key = register_sr25519_key::<T>(provider, KEY_TYPE, provider_index);
    let payload = commitment_payload::<T>(bucket_id, provider, commitment);
    let sig = sp_io::crypto::sr25519_sign(KEY_TYPE, &key, &payload).expect("signing should work");
    let signatures: BoundedVec<(T::AccountId, sp_runtime::MultiSignature), T::MaxPrimaryProviders> =
        alloc::vec![(provider.clone(), sp_runtime::MultiSignature::Sr25519(sig))]
            .try_into()
            .expect("one signature fits MaxPrimaryProviders");
    Pallet::<T>::checkpoint(
        RawOrigin::Signed(admin.clone()).into(),
        bucket_id,
        commitment,
        signatures,
    )
    .expect("checkpoint succeeds");
}

// Bounds required by `CheckChallengeResponse`, `DispatchTransaction::test_run`
// and the body of the `check_challenge_response` benchmark.
#[benchmarks(where
    T: Send + Sync,
    T::RuntimeCall: Dispatchable<Info = DispatchInfo, PostInfo = PostDispatchInfo>
        + IsSubType<Call<T>>
        + From<Call<T>>,
    T::RuntimeOrigin: AsSystemOriginSigner<T::AccountId>,
)]
mod benchmarks {
    use super::*;

    // ─────────────────────────────────────────────────────────────────────────
    // Provider Management
    // ─────────────────────────────────────────────────────────────────────────

    #[benchmark]
    fn register_provider() {
        let caller = funded_account::<T>("caller", 0);
        let multiaddr: BoundedVec<u8, T::MaxMultiaddrLength> =
            b"/ip4/127.0.0.1/tcp/3000".to_vec().try_into().unwrap();
        let public_key: BoundedVec<u8, ConstU32<64>> = [0u8; 32].to_vec().try_into().unwrap();
        let stake = T::MinProviderStake::get();

        #[extrinsic_call]
        register_provider(RawOrigin::Signed(caller), multiaddr, public_key, stake);
    }

    #[benchmark]
    fn deregister_provider() {
        let _provider = create_provider::<T>(0);
        // Need to remove all agreements first - just use a fresh provider with no agreements

        let provider2 = funded_account::<T>("provider2", 99);
        let multiaddr = b"/ip4/127.0.0.1/tcp/3001".to_vec();
        let public_key = [0u8; 32].to_vec();
        let stake = T::MinProviderStake::get();

        let _ = Pallet::<T>::register_provider(
            RawOrigin::Signed(provider2.clone()).into(),
            multiaddr.try_into().unwrap(),
            public_key.try_into().unwrap(),
            stake,
        );

        #[extrinsic_call]
        deregister_provider(RawOrigin::Signed(provider2));
    }

    #[benchmark]
    fn update_provider_settings() {
        let provider = create_provider::<T>(0);
        let settings = ProviderSettings {
            min_duration: 10u32.into(),
            max_duration: 10000u32.into(),
            price_per_byte: 100u32.into(),
            accepting_primary: true,
            replica_sync_price: Some(5000u32.into()),
            accepting_extensions: true,
            max_capacity: 1_000_000_000,
            min_agreement_bytes: 1_000,
        };

        #[extrinsic_call]
        update_provider_settings(RawOrigin::Signed(provider), settings);
    }

    #[benchmark]
    fn add_stake() {
        let provider = create_provider::<T>(0);
        let amount = T::MinProviderStake::get();

        #[extrinsic_call]
        add_stake(RawOrigin::Signed(provider), amount);
    }

    /// Worst case: provider has an existing agreement (storage read + write path).
    #[benchmark]
    fn block_extensions() {
        let admin = funded_account::<T>("admin", 0);
        let provider = create_provider::<T>(0);
        let bucket_id = setup_primary_agreement::<T>(&admin, &provider, 0);

        #[extrinsic_call]
        set_extensions_blocked(RawOrigin::Signed(provider), bucket_id, true);
    }

    /// Worst case: provider has a max-length multiaddr stored (max write size).
    #[benchmark]
    fn update_provider_multiaddr() {
        let provider = create_provider::<T>(0);
        let max_len = T::MaxMultiaddrLength::get() as usize;
        let multiaddr: BoundedVec<u8, T::MaxMultiaddrLength> =
            alloc::vec![b'x'; max_len].try_into().unwrap();

        #[extrinsic_call]
        update_provider_multiaddr(RawOrigin::Signed(provider), multiaddr);
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Bucket Management
    // ─────────────────────────────────────────────────────────────────────────

    #[benchmark]
    fn set_bucket_min_providers() {
        let admin = funded_account::<T>("admin", 0);
        let provider = create_provider::<T>(0);
        let bucket_id = setup_primary_agreement::<T>(&admin, &provider, 0);

        #[extrinsic_call]
        set_min_providers(RawOrigin::Signed(admin), bucket_id, 1);
    }

    #[benchmark]
    fn set_bucket_visibility() {
        let admin = funded_account::<T>("admin", 0);
        let bucket_id = setup_bucket::<T>(&admin);

        #[extrinsic_call]
        set_bucket_visibility(RawOrigin::Signed(admin), bucket_id, Visibility::Public);
    }

    #[benchmark]
    fn freeze_bucket() {
        let admin = funded_account::<T>("admin", 0);
        let provider = create_provider::<T>(0);
        let bucket_id = setup_primary_agreement::<T>(&admin, &provider, 0);

        // Need to create a checkpoint first
        let mmr_root = H256::repeat_byte(0xAB);
        checkpoint_signed_by::<T>(
            &admin,
            bucket_id,
            &provider,
            0,
            Commitment {
                mmr_root,
                start_seq: 0,
                leaf_count: 10,
            },
        );

        #[extrinsic_call]
        freeze_bucket(RawOrigin::Signed(admin), bucket_id);
    }

    #[benchmark]
    fn set_bucket_member() {
        let admin = funded_account::<T>("admin", 0);
        let new_member = funded_account::<T>("member", 1);
        let bucket_id = setup_bucket::<T>(&admin);

        #[extrinsic_call]
        set_member(
            RawOrigin::Signed(admin),
            bucket_id,
            new_member,
            storage_primitives::Role::Writer,
        );
    }

    #[benchmark]
    fn remove_bucket_member() {
        let admin = funded_account::<T>("admin", 0);
        let member = funded_account::<T>("member", 1);
        let bucket_id = setup_bucket::<T>(&admin);

        // Add member first
        let _ = Pallet::<T>::set_member(
            RawOrigin::Signed(admin.clone()).into(),
            bucket_id,
            member.clone(),
            storage_primitives::Role::Writer,
        );

        #[extrinsic_call]
        remove_member(RawOrigin::Signed(admin), bucket_id, member);
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Agreement Management
    // ─────────────────────────────────────────────────────────────────────────

    #[benchmark]
    fn create_bucket() {
        let admin = funded_account::<T>("admin", 0);

        #[extrinsic_call]
        create_bucket(RawOrigin::Signed(admin), 1, Visibility::Private);
    }

    /// Worst case: the caller, the depositor of the caller's member deposit
    /// and the bucket creator are three different accounts, so the call
    /// releases holds on two accounts. The caller's reverse index is full, so
    /// the call scans `MaxBucketsPerMember` entries and rewrites the index
    /// instead of deleting it.
    #[benchmark]
    fn delete_bucket() {
        let creator = funded_account::<T>("creator", 0);
        let depositor = funded_account::<T>("depositor", 1);
        let caller = funded_account::<T>("caller", 2);
        let bucket_id = setup_bucket::<T>(&creator);

        // Fill the caller's reverse index with other bucket ids, leaving one
        // slot for `bucket_id`. Ids count down from `BucketId::MAX` so they do
        // not match `bucket_id`.
        let other_buckets: BoundedVec<BucketId, T::MaxBucketsPerMember> = (0
            ..T::MaxBucketsPerMember::get().saturating_sub(1))
            .map(|i| BucketId::MAX - BucketId::from(i))
            .collect::<alloc::vec::Vec<_>>()
            .try_into()
            .expect("fewer than MaxBucketsPerMember ids");
        MemberBuckets::<T>::insert(&caller, other_buckets);

        // The creator adds `depositor` as admin, `depositor` adds the caller
        // as admin, then the creator and `depositor` remove themselves. The
        // caller remains as the only member, with a member deposit held on
        // `depositor`.
        Pallet::<T>::set_member_internal(&creator, bucket_id, depositor.clone(), Role::Admin)
            .expect("creator adds depositor");
        Pallet::<T>::set_member_internal(&depositor, bucket_id, caller.clone(), Role::Admin)
            .expect("depositor adds caller");
        Pallet::<T>::remove_member_internal(&creator, bucket_id, creator.clone())
            .expect("creator removes itself");
        Pallet::<T>::remove_member_internal(&depositor, bucket_id, depositor.clone())
            .expect("depositor removes itself");
        assert_eq!(
            BucketMembers::<T>::get(bucket_id, &caller).map(|m| m.depositor),
            Some(depositor)
        );

        #[extrinsic_call]
        delete_bucket(RawOrigin::Signed(caller.clone()), bucket_id);

        assert!(Buckets::<T>::get(bucket_id).is_none());
        assert_eq!(
            MemberBuckets::<T>::get(&caller).len() as u32,
            T::MaxBucketsPerMember::get().saturating_sub(1)
        );
    }

    /// Worst case: full signature verification + owner-nonce check and
    /// increment + bucket creation + agreement insertion.
    #[benchmark]
    fn create_bucket_with_primary() {
        let admin = funded_account::<T>("admin", 0);
        let provider = create_provider::<T>(0);

        // Generate an sr25519 key for the provider and store it so
        // verify_terms_signature can resolve a valid signer.
        let key = register_sr25519_key::<T>(&provider, KEY_TYPE, 0);
        let terms =
            build_primary_terms::<T>(&admin, BucketTarget::New, 1_000_000u64, 100u32.into());
        let signature = sign_terms::<T>(&key, &terms);

        #[extrinsic_call]
        create_bucket_with_primary(
            RawOrigin::Signed(admin),
            provider,
            terms,
            signature,
            Visibility::Private,
        );
    }

    /// Worst case: full signature verification + owner-nonce check and
    /// increment + agreement insertion + push onto a primary set one below
    /// `MaxPrimaryProviders`.
    #[benchmark]
    fn add_primary_provider() {
        let admin = funded_account::<T>("admin", 0);
        let first = create_provider::<T>(0);
        let bucket_id = setup_primary_agreement::<T>(&admin, &first, 0);

        // `Buckets` is measured, so both the read and the write scale with
        // `primary_providers`. Fill it to `MaxPrimaryProviders - 1` so the
        // call pushes onto the largest allowed set.
        for i in 1..T::MaxPrimaryProviders::get().saturating_sub(1) {
            let filler = funded_account::<T>("filler", i);
            add_primary_to_bucket::<T>(&admin, &filler, bucket_id, 1_000u64);
        }

        let provider = create_provider::<T>(1);
        let key = register_sr25519_key::<T>(&provider, KEY_TYPE, 1);
        let terms = build_primary_terms::<T>(
            &admin,
            BucketTarget::Existing(bucket_id),
            1_000_000u64,
            100u32.into(),
        );
        let signature = sign_terms::<T>(&key, &terms);

        #[extrinsic_call]
        add_primary_provider(
            RawOrigin::Signed(admin),
            bucket_id,
            provider,
            terms,
            signature,
        );
    }

    /// Worst case: replica signature verification + owner-nonce check
    /// and increment + agreement insertion on top of an existing bucket.
    #[benchmark]
    fn add_replica_provider() {
        let admin = funded_account::<T>("admin", 0);
        let primary = create_provider::<T>(0);
        let bucket_id = setup_primary_agreement::<T>(&admin, &primary, 0);

        let replica = create_provider::<T>(1);
        let key = register_sr25519_key::<T>(&replica, KEY_TYPE, 1);
        let terms = build_replica_terms::<T>(&admin, bucket_id, 1_000_000u64, 100u32.into());
        let signature = sign_terms::<T>(&key, &terms);

        #[extrinsic_call]
        add_replica_provider(
            RawOrigin::Signed(admin),
            bucket_id,
            replica,
            terms,
            signature,
        );
    }

    #[benchmark]
    fn top_up_agreement() {
        let admin = funded_account::<T>("admin", 0);
        let provider = create_provider::<T>(0);
        let bucket_id = setup_primary_agreement::<T>(&admin, &provider, 0);

        // Worst case: some blocks elapsed, so the call pays the provider.
        let elapsed_at = StorageProvider::<T>::current_anchor_block().saturating_add(10u32.into());
        set_block_number::<T>(elapsed_at);

        let additional_bytes = 500_000u64;
        let max_payment = funding::<T>() / 10u32.into();

        #[extrinsic_call]
        top_up_agreement(
            RawOrigin::Signed(admin),
            bucket_id,
            provider,
            additional_bytes,
            max_payment,
        );
    }

    #[benchmark]
    fn transfer_agreement_ownership() {
        let admin = funded_account::<T>("admin", 0);
        let provider = create_provider::<T>(0);
        let bucket_id = setup_primary_agreement::<T>(&admin, &provider, 0);
        let new_owner = funded_account::<T>("new_owner", 0);

        #[extrinsic_call]
        transfer_agreement_ownership(
            RawOrigin::Signed(admin),
            bucket_id,
            provider.clone(),
            new_owner.clone(),
        );

        assert_eq!(
            StorageAgreements::<T>::get(bucket_id, &provider).map(|a| a.owner),
            Some(new_owner)
        );
    }

    #[benchmark]
    fn extend_agreement() {
        let admin = funded_account::<T>("admin", 0);
        let provider = create_provider::<T>(0);
        let bucket_id = setup_primary_agreement::<T>(&admin, &provider, 0);

        // Worst case: a third-party payer after some elapsed blocks.
        let payer = funded_account::<T>("payer", 0);
        let elapsed_at = StorageProvider::<T>::current_anchor_block().saturating_add(10u32.into());
        set_block_number::<T>(elapsed_at);

        let additional_duration: BlockNumberFor<T> = 50u32.into();
        let max_payment = funding::<T>() / 10u32.into();

        #[extrinsic_call]
        extend_agreement(
            RawOrigin::Signed(payer),
            bucket_id,
            provider,
            additional_duration,
            max_payment,
        );
    }

    #[benchmark]
    fn end_agreement(a: Linear<0, 1>) {
        let admin = funded_account::<T>("admin", 0);
        let provider = create_provider::<T>(0);
        let bucket_id = setup_primary_agreement::<T>(&admin, &provider, 0);

        // a == 0 → Pay: one transfer to the provider.
        // a == 1 → Burn: the payment and the caller's premium go to `OnBurn`
        //          (worst case).
        let action = match a {
            0 => storage_primitives::EndAction::Pay,
            _ => storage_primitives::EndAction::Burn,
        };

        // Lock enough for the burned payment and its premium to each reach
        // the existential deposit, so that `OnBurn` can create its
        // destination account.
        let extra = <T::Currency as frame_support::traits::fungible::Inspect<T::AccountId>>::minimum_balance()
            .saturating_mul(1_000u32.into());
        StorageProvider::<T>::hold_payment(&admin, extra).expect("the admin has the funds");
        StorageAgreements::<T>::mutate(bucket_id, &provider, |agreement| {
            let agreement = agreement
                .as_mut()
                .expect("the benchmark opened this agreement");
            agreement.payment_locked = agreement.payment_locked.saturating_add(extra);
        });

        #[extrinsic_call]
        end_agreement(RawOrigin::Signed(admin), bucket_id, provider, action);
    }

    #[benchmark]
    fn claim_expired_agreement() {
        let admin = funded_account::<T>("admin", 0);
        let provider = create_provider::<T>(0);
        let bucket_id = setup_primary_agreement::<T>(&admin, &provider, 0);

        // Advance block past agreement expiry + settlement timeout
        let agreement = StorageProvider::<T>::storage_agreements(bucket_id, &provider).unwrap();
        let anchor_block = StorageProvider::<T>::current_anchor_block();
        let target_block: BlockNumberFor<T> = agreement
            .expires_at
            .saturating_add(T::SettlementTimeout::get())
            .saturating_add(anchor_block)
            .saturating_add(1u32.into());
        set_block_number::<T>(target_block);

        let caller = funded_account::<T>("caller", 0);

        #[extrinsic_call]
        claim_expired_agreement(RawOrigin::Signed(caller), bucket_id, provider);
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Checkpoints
    // ─────────────────────────────────────────────────────────────────────────

    /// Worst case: MaxPrimaryProviders all sign — every signature is verified.
    #[benchmark]
    fn checkpoint() {
        let admin = funded_account::<T>("admin", 0);
        let bucket_id = setup_bucket::<T>(&admin);
        let n = T::MaxPrimaryProviders::get();
        let mmr_root = H256::repeat_byte(0xAB);

        // Create n providers, each with an sr25519 keypair, and set up primary agreements.
        let mut provider_keys: alloc::vec::Vec<(T::AccountId, sp_core::sr25519::Public)> =
            alloc::vec::Vec::new();
        for i in 0..n {
            let provider = create_provider::<T>(i);
            let key = register_sr25519_key::<T>(&provider, KEY_TYPE, i);
            add_primary_to_bucket::<T>(&admin, &provider, bucket_id, 1_000_000);
            provider_keys.push((provider, key));
        }

        // Require all n providers to sign (worst case — maximum signature verifications).
        let _ =
            Pallet::<T>::set_min_providers(RawOrigin::Signed(admin.clone()).into(), bucket_id, n);

        let commitment = Commitment {
            mmr_root,
            start_seq: 0,
            leaf_count: 10,
        };
        let mut signatures: BoundedVec<
            (T::AccountId, sp_runtime::MultiSignature),
            T::MaxPrimaryProviders,
        > = BoundedVec::new();
        for (provider, key) in provider_keys {
            let payload = commitment_payload::<T>(bucket_id, &provider, commitment);
            let sig =
                sp_io::crypto::sr25519_sign(KEY_TYPE, &key, &payload).expect("signing should work");
            let _ = signatures.try_push((provider, sp_runtime::MultiSignature::Sr25519(sig)));
        }

        #[extrinsic_call]
        checkpoint(RawOrigin::Signed(admin), bucket_id, commitment, signatures);
    }

    /// Worst case: MaxPrimaryProviders new signatures are each verified and bits set.
    #[benchmark]
    fn extend_checkpoint() {
        let admin = funded_account::<T>("admin", 0);
        let bucket_id = setup_bucket::<T>(&admin);
        let n = T::MaxPrimaryProviders::get();
        let mmr_root = H256::repeat_byte(0xAB);

        // Create n providers with sr25519 keys and primary agreements.
        let mut provider_keys: alloc::vec::Vec<(T::AccountId, sp_core::sr25519::Public)> =
            alloc::vec::Vec::new();
        for i in 0..n {
            let provider = create_provider::<T>(i);
            let key = register_sr25519_key::<T>(&provider, KEY_TYPE, i);
            add_primary_to_bucket::<T>(&admin, &provider, bucket_id, 1_000_000);
            provider_keys.push((provider, key));
        }

        // Checkpoint signed by provider 0, then clear the signer bitfield so
        // every extend_checkpoint signature triggers a real verification +
        // bit-set. A chain reaches this state when the snapshot's only
        // signer is removed from the primaries and a new primary is added.
        let commitment = Commitment {
            mmr_root,
            start_seq: 0,
            leaf_count: 10,
        };
        checkpoint_signed_by::<T>(&admin, bucket_id, &provider_keys[0].0, 0, commitment);
        Buckets::<T>::mutate(bucket_id, |maybe_bucket| {
            let snapshot = maybe_bucket
                .as_mut()
                .and_then(|b| b.snapshot.as_mut())
                .expect("checkpoint created the snapshot");
            snapshot.primary_signers.fill(false);
        });

        let mut additional_signatures: BoundedVec<
            (T::AccountId, sp_runtime::MultiSignature),
            T::MaxPrimaryProviders,
        > = BoundedVec::new();
        for (provider, key) in provider_keys {
            let payload = commitment_payload::<T>(bucket_id, &provider, commitment);
            let sig =
                sp_io::crypto::sr25519_sign(KEY_TYPE, &key, &payload).expect("signing should work");
            let _ = additional_signatures
                .try_push((provider, sp_runtime::MultiSignature::Sr25519(sig)));
        }

        #[extrinsic_call]
        extend_checkpoint(RawOrigin::Signed(admin), bucket_id, additional_signatures);
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Challenge System
    // ─────────────────────────────────────────────────────────────────────────

    #[benchmark]
    fn challenge_checkpoint() {
        let admin = funded_account::<T>("admin", 0);
        let provider = create_provider::<T>(0);
        let bucket_id = setup_primary_agreement::<T>(&admin, &provider, 0);

        // Create checkpoint first
        let mmr_root = H256::repeat_byte(0xAB);
        checkpoint_signed_by::<T>(
            &admin,
            bucket_id,
            &provider,
            0,
            Commitment {
                mmr_root,
                start_seq: 0,
                leaf_count: 10,
            },
        );

        // Set provider's bit in snapshot bitfield (provider is at index 0)
        Buckets::<T>::mutate(bucket_id, |maybe_bucket| {
            if let Some(bucket) = maybe_bucket {
                if let Some(snapshot) = bucket.snapshot.as_mut() {
                    snapshot.primary_signers.set(0, true);
                }
            }
        });

        #[extrinsic_call]
        challenge_checkpoint(
            RawOrigin::Signed(admin),
            bucket_id,
            provider,
            ChunkLocation {
                leaf_index: 0,
                chunk_index: 0,
            },
        );
    }

    #[benchmark]
    fn challenge_off_chain() {
        let admin = funded_account::<T>("admin", 0);
        let provider = create_provider::<T>(0);
        let bucket_id = setup_primary_agreement::<T>(&admin, &provider, 0);

        // A snapshot over seq 0..1, so the call compares the challenged leaf
        // with the snapshot's range.
        checkpoint_signed_by::<T>(
            &admin,
            bucket_id,
            &provider,
            0,
            Commitment {
                mmr_root: H256::repeat_byte(0xCD),
                start_seq: 0,
                leaf_count: 1,
            },
        );

        // Generate sr25519 keypair via host functions (works in no_std benchmarks)
        let key_type = sp_core::crypto::KeyTypeId(*b"bnch");
        let public_key = sp_io::crypto::sr25519_generate(key_type, Some(b"//Benchmark".to_vec()));
        Providers::<T>::mutate(&provider, |maybe_provider| {
            if let Some(p) = maybe_provider {
                p.public_key = public_key.0.to_vec().try_into().unwrap();
            }
        });

        // Sign the commitment payload via host function. The snapshot ends
        // at seq 1, so `challenge_offchain` accepts leaf 1 of this commitment.
        let mmr_root = H256::repeat_byte(0xAB);
        let commitment = Commitment {
            mmr_root,
            start_seq: 0,
            leaf_count: 2,
        };
        let agreement_id = agreement_id_of::<T>(bucket_id, &provider);
        let encoded = commitment_payload::<T>(bucket_id, &provider, commitment);
        let sig = sp_io::crypto::sr25519_sign(key_type, &public_key, &encoded)
            .expect("signing should work");
        let signature = sp_runtime::MultiSignature::Sr25519(sig);

        #[extrinsic_call]
        challenge_offchain(
            RawOrigin::Signed(admin),
            bucket_id,
            provider,
            agreement_id,
            commitment,
            ChunkLocation {
                leaf_index: 1,
                chunk_index: 0,
            },
            signature,
        );
    }

    #[benchmark]
    fn challenge_replica() {
        let admin = funded_account::<T>("admin", 0);
        let provider = create_provider::<T>(0);
        let replica_provider = create_provider::<T>(1);
        let bucket_id = setup_primary_agreement::<T>(&admin, &provider, 0);

        // Create checkpoint so bucket has a snapshot
        let mmr_root = H256::repeat_byte(0xAB);
        checkpoint_signed_by::<T>(
            &admin,
            bucket_id,
            &provider,
            0,
            Commitment {
                mmr_root,
                start_seq: 0,
                leaf_count: 10,
            },
        );

        // Open the replica agreement via the signed-terms helper.
        let replica_key = setup_replica_agreement::<T>(&admin, bucket_id, &replica_provider, 1);

        // Confirm replica sync so replica has a last_sync root
        let roots: [Option<H256>; 7] = [Some(mmr_root), None, None, None, None, None, None];
        let sig = sign_sync_roots::<T>(&replica_key, bucket_id, &replica_provider, &roots);
        Pallet::<T>::confirm_replica_sync(
            RawOrigin::Signed(replica_provider.clone()).into(),
            bucket_id,
            roots,
            sig,
        )
        .expect("confirm_replica_sync succeeds");

        #[extrinsic_call]
        challenge_replica(
            RawOrigin::Signed(admin),
            bucket_id,
            replica_provider,
            ChunkLocation {
                leaf_index: 0,
                chunk_index: 0,
            },
        );
    }

    /// `Proof` response — hashes MaxChunkSize bytes and verifies MMR + Merkle proofs
    /// in their worst case, so the flat weight bounds every verification.
    #[benchmark]
    fn respond_to_challenge_proof() {
        let admin = funded_account::<T>("admin", 0);
        let provider = create_provider::<T>(0);
        let bucket_id = setup_primary_agreement::<T>(&admin, &provider, 0);

        // Chunk tree: the largest `data_size` gives the most chunks, and chunk 0
        // of that tree has a sibling at every level, so the chunk proof has the
        // most siblings the pallet accepts.
        let chunk_size = T::MaxChunkSize::get() as usize;
        let chunk_bytes = alloc::vec![0xBEu8; chunk_size];
        let chunk_data: BoundedVec<u8, T::MaxChunkSize> =
            BoundedVec::try_from(chunk_bytes.clone()).unwrap();

        let data_size = u64::MAX;
        // The chunk count comes from the leaf, as in `respond_to_challenge`;
        // it does not depend on `data_root`.
        let size_only = storage_primitives::MmrLeaf {
            leaf_version: storage_primitives::LEAF_VERSION,
            data_root: H256::zero(),
            data_size,
        };
        let depth = size_only.chunk_count().unwrap().ilog2();
        let siblings: alloc::vec::Vec<H256> = (0..depth)
            .map(|level| {
                let mut sibling = [0u8; 32];
                sibling[28..].copy_from_slice(&(level + 1).to_be_bytes());
                H256(sibling)
            })
            .collect();
        let data_root = siblings.iter().fold(
            storage_primitives::hash_leaf(&chunk_bytes),
            |node, sibling| storage_primitives::hash_children(node, *sibling),
        );
        let (commitment, mmr_proof) = worst_case_mmr_proof(storage_primitives::MmrLeaf {
            data_root,
            ..size_only
        });
        let chunk_proof = siblings;

        let challenge_id = insert_challenge::<T>(
            bucket_id,
            &provider,
            &admin,
            commitment,
            ChunkLocation {
                leaf_index: 0,
                chunk_index: 0,
            },
        );

        let response: ChallengeResponse<T> = ChallengeResponse::Proof {
            chunk_data,
            mmr_proof,
            chunk_proof,
        };

        #[extrinsic_call]
        respond_to_challenge(RawOrigin::Signed(provider), challenge_id, response);
    }

    /// `ChunkOutOfRange` response — verifies the worst-case MMR proof for a
    /// `chunk_index` at the leaf's chunk count.
    #[benchmark]
    fn respond_to_challenge_chunk_out_of_range() {
        let admin = funded_account::<T>("admin", 0);
        let provider = create_provider::<T>(0);
        let bucket_id = setup_primary_agreement::<T>(&admin, &provider, 0);

        let leaf = storage_primitives::MmrLeaf {
            leaf_version: storage_primitives::LEAF_VERSION,
            data_root: H256::repeat_byte(0xAA),
            data_size: 1,
        };
        let chunk_index = leaf.chunk_count().unwrap();
        let (commitment, mmr_proof) = worst_case_mmr_proof(leaf);
        let challenge_id = insert_challenge::<T>(
            bucket_id,
            &provider,
            &admin,
            commitment,
            ChunkLocation {
                leaf_index: 0,
                chunk_index,
            },
        );
        let response: ChallengeResponse<T> = ChallengeResponse::ChunkOutOfRange { mmr_proof };

        #[extrinsic_call]
        respond_to_challenge(RawOrigin::Signed(provider), challenge_id, response);
    }

    /// `Deleted` response — admin check + sr25519 signature verification on the deletion payload.
    #[benchmark]
    fn respond_to_challenge_deleted() {
        let admin = funded_account::<T>("admin", 0);
        let provider = create_provider::<T>(0);
        let bucket_id = setup_primary_agreement::<T>(&admin, &provider, 0);

        // Worst case: the admin's account key fails, then its provider key verifies.
        let _ = Pallet::<T>::register_provider(
            RawOrigin::Signed(admin.clone()).into(),
            b"/ip4/127.0.0.1/tcp/3001".to_vec().try_into().unwrap(),
            [0u8; 32].to_vec().try_into().unwrap(),
            T::MinProviderStake::get(),
        );
        let admin_key = register_sr25519_key::<T>(&admin, KEY_TYPE, u32::MAX);

        let challenge_id = insert_challenge::<T>(
            bucket_id,
            &provider,
            &admin,
            Commitment {
                mmr_root: H256::repeat_byte(0xCD),
                start_seq: 0,
                leaf_count: 1,
            },
            ChunkLocation {
                leaf_index: 0,
                chunk_index: 0,
            },
        );

        let new_mmr_root = H256::repeat_byte(0xEF);
        let new_start_seq: u64 = 1; // must be > challenge.commitment.start_seq (0) + leaf_index (0)
        let encoded = commitment_payload::<T>(
            bucket_id,
            &provider,
            Commitment {
                mmr_root: new_mmr_root,
                start_seq: new_start_seq,
                leaf_count: 0,
            },
        );
        let sig = sp_io::crypto::sr25519_sign(KEY_TYPE, &admin_key, &encoded)
            .expect("signing should work");
        let admin_signature = sp_runtime::MultiSignature::Sr25519(sig);

        let response: ChallengeResponse<T> = ChallengeResponse::Deleted {
            new_mmr_root,
            new_start_seq,
            admin: admin.clone(),
            admin_signature,
        };

        #[extrinsic_call]
        respond_to_challenge(RawOrigin::Signed(provider), challenge_id, response);
    }

    /// `Superseded` response — bucket-snapshot lookup + sequence-number comparison (cheapest path).
    #[benchmark]
    fn respond_to_challenge_superseded() {
        let admin = funded_account::<T>("admin", 0);
        let provider = create_provider::<T>(0);
        let bucket_id = setup_primary_agreement::<T>(&admin, &provider, 0);

        // `Superseded` requires the bucket to have a snapshot whose
        // (start_seq + leaf_count) exceeds the challenged sequence. A
        // checkpoint with leaf_count > 0 satisfies this for our challenge
        // at seq 0.
        let mmr_root = H256::repeat_byte(0xAB);
        checkpoint_signed_by::<T>(
            &admin,
            bucket_id,
            &provider,
            0,
            Commitment {
                mmr_root,
                start_seq: 0,
                leaf_count: 10,
            },
        );

        let challenge_id = insert_challenge::<T>(
            bucket_id,
            &provider,
            &admin,
            Commitment {
                mmr_root: H256::repeat_byte(0xCD),
                start_seq: 0,
                leaf_count: 1,
            },
            ChunkLocation {
                leaf_index: 0,
                chunk_index: 0,
            },
        );

        let response: ChallengeResponse<T> = ChallengeResponse::Superseded;

        #[extrinsic_call]
        respond_to_challenge(RawOrigin::Signed(provider), challenge_id, response);
    }

    /// Challenger withdraws before any response: one `take`, both pending
    /// counters down, deposit released.
    #[benchmark]
    fn cancel_challenge() {
        let admin = funded_account::<T>("admin", 0);
        let provider = create_provider::<T>(0);
        let bucket_id = setup_primary_agreement::<T>(&admin, &provider, 0);

        // `insert_challenge` writes the challenge with `deposit: 100` but
        // holds nothing and bumps no counters; set both up so the release
        // and decrement paths do real work.
        StorageProvider::<T>::hold_challenge_deposit(&admin, 100u32.into()).unwrap();
        let challenge_id = insert_challenge::<T>(
            bucket_id,
            &provider,
            &admin,
            Commitment {
                mmr_root: H256::zero(),
                start_seq: 0,
                leaf_count: 1,
            },
            ChunkLocation {
                leaf_index: 0,
                chunk_index: 0,
            },
        );
        Providers::<T>::mutate(&provider, |p| p.as_mut().unwrap().pending_challenges = 1);

        #[extrinsic_call]
        cancel_challenge(RawOrigin::Signed(admin.clone()), challenge_id);

        assert!(Challenges::<T>::get(challenge_id.deadline, challenge_id.index).is_none());
        assert_eq!(
            Providers::<T>::get(&provider).unwrap().pending_challenges,
            0
        );
        let still_held = <T::Currency as frame_support::traits::fungible::InspectHold<
            T::AccountId,
        >>::balance_on_hold(&HoldReason::ChallengeDeposit.into(), &admin);
        assert_eq!(still_held, 0u32.into());
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Replica Sync
    // ─────────────────────────────────────────────────────────────────────────

    #[benchmark]
    fn confirm_replica_sync() {
        let admin = funded_account::<T>("admin", 0);
        let provider = create_provider::<T>(0);
        let replica_provider = create_provider::<T>(1);
        let bucket_id = setup_primary_agreement::<T>(&admin, &provider, 0);

        // Create checkpoint so bucket has a snapshot with known mmr_root
        let mmr_root = H256::repeat_byte(0xAB);
        checkpoint_signed_by::<T>(
            &admin,
            bucket_id,
            &provider,
            0,
            Commitment {
                mmr_root,
                start_seq: 0,
                leaf_count: 10,
            },
        );

        // Open the replica agreement via the signed-terms helper.
        let replica_key = setup_replica_agreement::<T>(&admin, bucket_id, &replica_provider, 1);

        // roots[0] matches current snapshot mmr_root
        let roots: [Option<H256>; 7] = [Some(mmr_root), None, None, None, None, None, None];
        let signature = sign_sync_roots::<T>(&replica_key, bucket_id, &replica_provider, &roots);

        #[extrinsic_call]
        confirm_replica_sync(
            RawOrigin::Signed(replica_provider),
            bucket_id,
            roots,
            signature,
        );
    }

    #[benchmark]
    fn top_up_replica_sync_balance() {
        let admin = funded_account::<T>("admin", 0);
        let provider = create_provider::<T>(0);
        let replica_provider = create_provider::<T>(1);
        let bucket_id = setup_primary_agreement::<T>(&admin, &provider, 0);

        // Open the replica agreement via the signed-terms helper.
        setup_replica_agreement::<T>(&admin, bucket_id, &replica_provider, 1);

        // Worst case: a third-party payer.
        let payer = funded_account::<T>("payer", 0);
        let top_up_amount = funding::<T>() / 50u32.into();

        #[extrinsic_call]
        top_up_replica_sync_balance(
            RawOrigin::Signed(payer),
            bucket_id,
            replica_provider,
            top_up_amount,
        );
    }

    #[benchmark]
    fn resolve_expired_challenge() {
        let deadline: BlockNumberFor<T> = 200u32.into();
        let deposit: BalanceOf<T> = 100u32.into();
        let provider = create_provider::<T>(0);
        let challenger = funded_account::<T>("challenger", 0);
        let _ = StorageProvider::<T>::hold_challenge_deposit(&challenger, deposit);
        // The bucket exists, so the call slashes. The refund for a deleted
        // bucket writes less.
        let admin = funded_account::<T>("admin", 0);
        let bucket_id = setup_bucket::<T>(&admin);
        let challenge = Challenge::<T> {
            bucket_id,
            provider: provider.clone(),
            challenger,
            agreement_id: AgreementId::default(),
            commitment: Commitment {
                mmr_root: H256::zero(),
                start_seq: 0,
                leaf_count: 1,
            },
            kind: ChallengeKind::Checkpoint,
            target: ChunkLocation {
                leaf_index: 0,
                chunk_index: 0,
            },
            deposit,
            authorized: false,
            created_at: deadline.saturating_sub(T::ChallengeTimeout::get()),
        };
        Challenges::<T>::insert(deadline, 0u16, challenge);
        Providers::<T>::mutate(&provider, |p| p.as_mut().unwrap().pending_challenges = 1);
        NextChallengeIndex::<T>::insert(deadline, 1u16);
        let caller = funded_account::<T>("caller", 0);
        set_block_number::<T>(deadline.saturating_add(1u32.into()));

        #[extrinsic_call]
        resolve_expired_challenge(
            RawOrigin::Signed(caller),
            ChallengeId { deadline, index: 0 },
        );

        assert!(Challenges::<T>::get(deadline, 0).is_none());
        assert_eq!(
            Providers::<T>::get(&provider).unwrap().stake,
            BalanceOf::<T>::default()
        );
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Transaction Extension
    // ─────────────────────────────────────────────────────────────────────────

    /// `CheckChallengeResponse` for a valid `respond_to_challenge`: `validate`
    /// reads the anchor block and `Challenges`, compares the signer and builds
    /// the `provides` tag. The extension does not read the response, so the
    /// benchmark uses the smallest variant.
    #[benchmark]
    fn check_challenge_response() {
        let admin = funded_account::<T>("admin", 0);
        let provider = create_provider::<T>(0);
        let bucket_id = setup_primary_agreement::<T>(&admin, &provider, 0);
        // Set the anchor block as a live chain does before any transaction.
        // Without it, the runtimes' anchor block provider reads a second
        // storage item, which does not occur on a live chain.
        set_block_number::<T>(1u32.into());
        let challenge_id = insert_challenge::<T>(
            bucket_id,
            &provider,
            &admin,
            Commitment {
                mmr_root: H256::zero(),
                start_seq: 0,
                leaf_count: 1,
            },
            ChunkLocation {
                leaf_index: 0,
                chunk_index: 0,
            },
        );
        let call: T::RuntimeCall = Call::<T>::respond_to_challenge {
            challenge_id,
            response: ChallengeResponse::Superseded,
        }
        .into();
        let info = DispatchInfo::default();

        #[block]
        {
            CheckChallengeResponse::<T>::new()
                .test_run(
                    RawOrigin::Signed(provider).into(),
                    &call,
                    &info,
                    0,
                    0,
                    |_| Ok(().into()),
                )
                .unwrap()
                .unwrap();
        }
    }

    impl_benchmark_test_suite!(Pallet, crate::mock::new_test_ext(), crate::mock::Test);
}
