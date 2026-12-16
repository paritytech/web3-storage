# Plan: move bucket members out of `Bucket` into `BucketMembers` (#299)

## Problem & requirements

Issue: https://github.com/paritytech/web3-storage/issues/299 (author eskimor, the design owner).
`Bucket.members` (`crates/pallets/storage-provider/src/types.rs:251`) is a `BoundedVec<Member<T>, T::MaxMembers>` stored inline.
Every `Buckets::get`/`try_mutate` decodes and re-encodes it, including `checkpoint` (`crates/pallets/storage-provider/src/lib.rs:2103`) and `extend_checkpoint` (`crates/pallets/storage-provider/src/lib.rs:2199`), which only need the caller's role.
Every membership check is a linear scan (`crates/pallets/storage-provider/src/impls/members.rs:9-87`).

Functional requirements (from design v2.9, the spec):
- `BucketMembers: StorageDoubleMap<Blake2_128Concat BucketId, Blake2_128Concat AccountId, Member<T>>` (`docs/design/scalable-web3-storage-implementation.md:565-587`).
  `Member` drops `account` (it is the key) and keeps `role`, `depositor`, `deposit`.
- `Bucket` drops `members` and gains `member_count: u32` and `admin_count: u32` (`docs/design/scalable-web3-storage-implementation.md:612-617`).
- `MaxMembers` stays as the cap on `member_count`; adding a member at the cap fails with `TooManyMembers` (`docs/design/scalable-web3-storage-implementation.md:250-252`, `:2065-2066`).
  Reference value `1000` (`docs/design/scalable-web3-storage-implementation.md:341`).
- Every auth check is one point read of `(bucket_id, account)`. No call iterates members.
- `set_member` / `remove_member` maintain `member_count` and `admin_count`; last-admin check reads `admin_count` (`docs/design/scalable-web3-storage-implementation.md:2042-2068`, `:2094-2097`).
- `delete_bucket` requires `member_count == 1` (caller is the only member, so the only admin), else `BucketHasMembers`; removes the caller's `BucketMembers` + `MemberBuckets` entries, releases its member deposit, then the bucket and its deposit (`docs/design/scalable-web3-storage-implementation.md:1968-1989`).
  Weight becomes constant (no member loop).
- Runtime API: `bucket_info` returns `member_count`/`admin_count`, not the member list; new `bucket_members(bucket_id, start_after: Option<AccountId>, limit: u32) -> Vec<(AccountId, Role)>` in `BucketMembers` key order (`docs/design/scalable-web3-storage-implementation.md:1729-1735`).
- Storage migration v1 → v2 for the live PreviewNet chain (v0.5.3-paseo ships storage version 1 with inline members).
- All off-chain readers of `Bucket.members` switch to the `bucket_members` runtime API (user decision).

Non-functional: checkpoint path PoV shrinks by the member vec; no unbounded iteration in any extrinsic; CI green (clippy, fmt, zepter, docs-site, coverage, try-runtime).

## Approach

Follow the design text exactly for the slice it defines for `BucketMembers`.
Key decisions and why:
- **Value is the full `Member<T>`, not `Role`** (issue proposal used `Role`): the design keeps `depositor` + `deposit` per entry so removal refunds the admin that paid. Design wins over the issue.
- **`MaxMembers` stays as a counter cap** (issue said "effectively unbounded"): design keeps it, now checked against `member_count` instead of a vec bound. Raise both runtimes from 100 to 1000 to match the design table; the cap no longer costs checkpoint PoV.
- **`delete_bucket` = only-member rule** (issue offered paged removal / lazy reaping): design picks "every other member must be removed first". Bounded, no cursor state, no tombstones.
- **`MemberBuckets` unchanged** (user decision): keep `Account -> BoundedVec<BucketId, MaxBucketsPerMember>` and its maintenance. The design's reshape to a double map + `member_buckets` runtime API goes to a drafted follow-up issue (task t10).
- **Off-chain reads via runtime API** (user decision): provider-node, Rust client, TS SDK, provider UI, explorer and examples page through `bucket_members` instead of decoding `Buckets` storage.
- **Error rename** `MaxMembersReached` → `TooManyMembers` (design name); new `BucketHasMembers`.
- **Runtime API version** 2 → 3. No `#[changed_in]` shim: clients regenerate bindings with the upgrade; no off-chain caller of `bucket_info` exists (searched, see log).
- **Single-block migration** `VersionedMigration<1, 2>`: PreviewNet has few buckets and ≤100 members each; same pattern as `MigrateV0ToV1` (`crates/pallets/storage-provider/src/migrations/v1.rs:300-306`).

Rejected:
- Hybrid (Admin/Writer inline, Readers in a map): two code paths; the issue itself rejects it.
- Shrinking `MaxMembers` to ~16 and keeping the vec: breaks the Reader-ACL use case (issue "Expected cardinality").
- Raw `BucketMembers` prefix reads in clients: couples clients to storage layout; user picked the runtime API.

## Components affected

Pallet (`crates/pallets/storage-provider/`):
- `src/types.rs` - `Member` (drop `account`), `Bucket` (drop `members`, add counters).
- `src/lib.rs` - new `BucketMembers` storage; errors; `delete_bucket` rules and weight; `STORAGE_VERSION` 1→2; doc comments of `set_member`/`remove_member`/`delete_bucket`/`MaxMembers`.
- `src/impls/members.rs` - point-read `ensure_admin`, `ensure_writer_or_admin`, `is_member`; remove `locate_member`; rewrite `set_member_internal`, `remove_member_internal`.
- `src/impls/buckets.rs` - `create_bucket_internal` writes the admin entry + counters; `remove_bucket_internal` removes only the caller's entry.
- `src/impls/deposits.rs` - footprints.
- `src/impls/queries.rs` - `query_bucket_info`, new `query_bucket_members`.
- `src/runtime_api.rs` - `BucketResponse`, `bucket_members`, api_version 3.
- `src/impls/try_state.rs` - deposits, counters, reverse-index checks over `BucketMembers`.
- `src/migrations.rs` + new `src/migrations/v2.rs`.
- `src/benchmarking.rs`, `src/weights.rs` - `delete_bucket()` without `m`; placeholder weights marked `// TODO: needs re-benchmarking`.
- `precompiles/src/lib.rs:233-242` - `delete_bucket` weight call.
- Callers of `ensure_admin(&who, &bucket)`: `src/lib.rs:1388,1468,1491,1535,1718,2107,2203,2465`, `src/impls/agreements.rs:178`; `is_authorized*` in `src/impls/challenges.rs:118,126`.
- Tests in `src/tests/` (bucket.rs, member_buckets.rs, agreement.rs, genesis.rs, error_paths.rs, runtime_api.rs, try_state.rs, migration_v1.rs) + new migration_v2.rs.

Runtimes:
- `runtimes/web3-storage-local/src/storage.rs:83`, `runtimes/web3-storage-paseo/src/storage.rs:91` - `MaxMembers` 1000.
- `runtimes/*/src/lib.rs:788-793` - `bucket_members` impl; spec_version bump (paseo 5_003 → 5_004, local 4_020 → 4_021).
- `runtimes/web3-storage-paseo/src/migrations.rs` - append `MigrateV1ToV2<Runtime>`.
- `runtimes/*/src/weights/pallet_storage_provider.rs` - `delete_bucket()` signature.

Generated bindings (own commit): `crates/storage-subxt/metadata/storage_paseo_runtime.scale` + `crates/storage-subxt/src/storage_paseo_runtime.rs` (`just subxt-codegen`), `packages/papi/.papi/` descriptors.

Off-chain:
- `provider-node/src/membership.rs:49-135` - auth cache reads `Buckets` for visibility/existence and pages `bucket_members` for the list.
- `clients/storage/src/admin.rs:470-500` - `get_bucket_info` members via runtime API.
- `packages/storage/src/buckets.ts:43-89` - `getBucketInfos` members via `api.apis.StorageProviderApi.bucket_members`.
- `user-interfaces/provider/src/lib/chain-client.ts:443`, `user-interfaces/explorer/src/lib/explorer-client.ts:293`, `examples/papi/support.ts:35-44`.
- s3-ui / drive-ui use the SDK's `info.members` (`user-interfaces/s3-ui/src/lib/s3-client.ts:277-280`, `user-interfaces/drive-ui/src/lib/drive-client.ts:293-296`) - no change expected.

Cross-cutting:
- Security: the deposit per member entry stays (already present, `crates/pallets/storage-provider/src/impls/members.rs:131`), so spam is priced. Admin rules unchanged.
- Performance: checkpoint/extend_checkpoint `Buckets` read drops the member vec; auth adds one `BucketMembers` point read (~33 B value + key).
- Failure: migration must not lose a member or a deposit ticket; try-runtime pre/post checks count members and deposits.
- Integration: provider auth cache invalidation stays event-driven (`MemberSet`/`MemberRemoved` → `BucketMembershipChanged`, `provider-node/src/event_decoding.rs:176`); events are unchanged.

## Draft code

`crates/pallets/storage-provider/src/types.rs` (modified)
```rust
/// A bucket member. The member's account is the `BucketMembers` key.
#[derive(Clone, PartialEq, Eq, Encode, Decode, TypeInfo, MaxEncodedLen, Debug)]
#[scale_info(skip_type_params(T))]
pub struct Member<T: Config> {
    pub role: Role,
    pub depositor: T::AccountId,
    pub deposit: TicketOf<T>,
}

#[derive(Clone, PartialEq, Eq, Encode, Decode, TypeInfo, Debug)]
#[scale_info(skip_type_params(T))]
pub struct Bucket<T: Config> {
    /// Number of `BucketMembers` entries for this bucket, at most `T::MaxMembers`.
    pub member_count: u32,
    /// Number of members with role `Admin`, at least 1.
    pub admin_count: u32,
    pub visibility: Visibility,
    pub frozen_start_seq: Option<u64>,
    pub min_providers: u32,
    pub primary_providers: BoundedVec<T::AccountId, T::MaxPrimaryProviders>,
    pub snapshot: Option<BucketSnapshot<BlockNumberFor<T>>>,
    pub historical_roots: [(u32, Commitment); 6],
    pub total_snapshots: u32,
    pub creator: T::AccountId,
    pub deposit: TicketOf<T>,
}
```

`crates/pallets/storage-provider/src/lib.rs` (modified)
```rust
const STORAGE_VERSION: StorageVersion = StorageVersion::new(2);

#[pallet::storage]
pub type BucketMembers<T: Config> = StorageDoubleMap<
    _, Blake2_128Concat, BucketId, Blake2_128Concat, T::AccountId, Member<T>,
>;

#[pallet::error]
pub enum Error<T> {
    // ...
    /// The bucket already has `MaxMembers` members.   (replaces MaxMembersReached)
    TooManyMembers,
    /// `delete_bucket` needs the caller to be the bucket's only member.
    BucketHasMembers,
}

#[pallet::call_index(19)]
#[pallet::weight(T::WeightInfo::delete_bucket())]
pub fn delete_bucket(origin: OriginFor<T>, bucket_id: BucketId) -> DispatchResult;
```

`crates/pallets/storage-provider/src/impls/members.rs` (modified)
```rust
impl<T: Config> Pallet<T> {
    pub(crate) fn ensure_admin(who: &T::AccountId, bucket_id: BucketId) -> DispatchResult; // NotBucketAdmin
    pub(crate) fn ensure_writer_or_admin(who: &T::AccountId, bucket_id: BucketId) -> DispatchResult; // NotBucketWriter
    fn is_member(who: &T::AccountId, bucket_id: BucketId) -> bool;
    pub(crate) fn is_authorized(who: &T::AccountId, bucket_id: BucketId) -> bool;
    pub(crate) fn is_authorized_for_private(who: &T::AccountId, bucket_id: BucketId, bucket: &Bucket<T>) -> bool;
    pub(crate) fn remove_from_member_index(member: &T::AccountId, bucket_id: BucketId); // unchanged
    pub fn set_member_internal(caller: &T::AccountId, bucket_id: BucketId, member: T::AccountId, role: Role) -> DispatchResult;
    pub fn remove_member_internal(caller: &T::AccountId, bucket_id: BucketId, member: T::AccountId) -> DispatchResult;
    // locate_member: removed
}
```

`crates/pallets/storage-provider/src/impls/buckets.rs` (modified)
```rust
/// Removes a bucket whose only member is `admin`: drops that member entry and
/// its reverse-index entry, then the bucket and its deposit.
pub(crate) fn remove_bucket_internal(bucket_id: BucketId, bucket: Bucket<T>, admin: &T::AccountId) -> DispatchResult;
pub(crate) fn create_bucket_internal(admin: &T::AccountId, min_providers: u32, initial_primary: Option<&T::AccountId>, visibility: Visibility) -> Result<BucketId, DispatchError>; // signature unchanged
```

`crates/pallets/storage-provider/src/impls/deposits.rs` (modified)
```rust
/// A `BucketMembers` entry (hashed keys + `Member`) and the bucket id it adds
/// to the member's `MemberBuckets` entry. Two items.
pub fn member_footprint() -> Footprint;
/// `bucket_footprint`: drop `one_member`, add two `u32` counters.
pub fn bucket_footprint() -> Footprint;
```

`crates/pallets/storage-provider/src/runtime_api.rs` (modified)
```rust
pub struct BucketResponse {
    pub bucket_id: BucketId,
    pub member_count: u32,
    pub admin_count: u32,
    pub frozen_start_seq: Option<u64>,
    pub min_providers: u32,
    pub primary_providers: Vec<Vec<u8>>,
    pub snapshot: Option<BucketSnapshot<u32>>,
    pub total_snapshots: u32,
    pub visibility: Visibility,
}
// BucketMemberResponse: removed (bucket_members returns tuples)

#[api_version(3)]
pub trait StorageProviderApi<AccountId, BlockNumber, Balance> {
    /// A bucket's members and roles, at most `limit`, in `BucketMembers` key
    /// order, starting after `start_after`.
    fn bucket_members(bucket_id: BucketId, start_after: Option<AccountId>, limit: u32) -> Vec<(AccountId, Role)>;
}
```

`crates/pallets/storage-provider/src/impls/queries.rs` (modified)
```rust
pub fn query_bucket_info(bucket_id: BucketId) -> Option<crate::runtime_api::BucketResponse>;
pub fn query_bucket_members(bucket_id: BucketId, start_after: Option<T::AccountId>, limit: u32) -> Vec<(T::AccountId, Role)>;
```

`crates/pallets/storage-provider/src/migrations/v2.rs` (new)
```rust
//! Storage version 1 → 2: moves `Bucket.members` into `BucketMembers`
//! and sets `member_count` / `admin_count`. Tickets move unchanged.
pub(crate) mod v1 {
    #[derive(Encode, Decode)] pub struct Member<T: Config> { pub account: T::AccountId, pub role: Role, pub depositor: T::AccountId, pub deposit: TicketOf<T> }
    #[derive(Encode, Decode)] pub struct Bucket<T: Config> { pub members: BoundedVec<Member<T>, T::MaxMembers>, pub visibility: Visibility, pub frozen_start_seq: Option<u64>, pub min_providers: u32, pub primary_providers: BoundedVec<T::AccountId, T::MaxPrimaryProviders>, pub snapshot: Option<BucketSnapshot<BlockNumberFor<T>>>, pub historical_roots: [(u32, Commitment); 6], pub total_snapshots: u32, pub creator: T::AccountId, pub deposit: TicketOf<T> }
}
pub struct InnerMigrateV1ToV2<T>(PhantomData<T>);
impl<T: Config> UncheckedOnRuntimeUpgrade for InnerMigrateV1ToV2<T> {
    fn on_runtime_upgrade() -> Weight;
    #[cfg(feature = "try-runtime")] fn pre_upgrade() -> Result<Vec<u8>, TryRuntimeError>;
    #[cfg(feature = "try-runtime")] fn post_upgrade(state: Vec<u8>) -> Result<(), TryRuntimeError>;
}
pub type MigrateV1ToV2<T> = VersionedMigration<1, 2, InnerMigrateV1ToV2<T>, Pallet<T>, <T as frame_system::Config>::DbWeight>;
```

`crates/pallets/storage-provider/src/weights.rs` (modified): `fn delete_bucket() -> Weight;` (was `delete_bucket(m: u32)`).

Off-chain (signatures only):
- `packages/storage/src/buckets.ts`: `export async function getBucketMembers(api: ParachainApi, bucketId: bigint, readOpts?: { at: "best" | "finalized" }): Promise<BucketMember[]>` (pages until a page shorter than the limit); `getBucketInfos` uses it.
- `clients/storage/src/substrate.rs`: `pub async fn fetch_bucket_members<C>(at: &ClientAtBlock<PolkadotConfig, C>, bucket_id: BucketId) -> Result<Vec<(AccountId32, Role)>, ClientError>`.
- `provider-node/src/membership.rs`: private `async fn fetch_members(at: &..., bucket_id: BucketId) -> Result<Vec<Member>, MembershipError>`.

## Dependencies & risks

- Order: pallet (t1-t5) → runtime config + weights (t6) → regenerate bindings (t7, needs a built runtime on a running chain) → off-chain (t8, t9) → e2e (t11).
- Bindings regeneration needs the `subxt` CLI and a running chain (`just subxt-codegen`, `justfile:271-285`) and PAPI metadata update in `packages/papi/.papi/`.
- Benchmarks: `delete_bucket`, `set_bucket_member`, `remove_bucket_member`, and all extrinsics whose proof size included the `Buckets` vec (checkpoint etc.) need re-benching. Do not run `/cmd bench`; tell the user. Use placeholder weights marked `// TODO: needs re-benchmarking`.
- `delete_bucket` behavior change: callers that delete a bucket with members now fail with `BucketHasMembers`. Check e2e scripts (`examples/papi/e2e/09-drive-lifecycle.ts`, `examples/papi/e2e/10-edge-cases-and-adversarial.ts`) and UIs' delete flows.
- Migration on live PreviewNet: single block; weight grows with total members (≤ buckets × 100). try-runtime against PreviewNet should run before release.
- `migration_v1` tests may assert `StorageVersion == STORAGE_VERSION`; bumping to 2 breaks such assertions (`crates/pallets/storage-provider/src/tests/migration_v1.rs`).
- Error indices shift in metadata (`TooManyMembers` rename keeps the slot; `BucketHasMembers` adds one). Clients regenerate.

## Non-goals

- `MemberBuckets` reshape and `member_buckets` runtime API (follow-up issue, t10).
- Design's relaxation that open challenges do not block `delete_bucket` (`docs/design/scalable-web3-storage-implementation.md:1975-1977`); keep `ensure_no_pending_challenge` (`crates/pallets/storage-provider/src/lib.rs:1395`).
- Design's `OwnsPrimaryAgreement` admin check (`docs/design/scalable-web3-storage-implementation.md:2044-2051`).
- Other v2.9 `Bucket` fields (`next_agreement_id`, `MaxPrimarySlots`).
- Provider auth cache redesign (per-account point reads instead of a member list).
- Editing `docs/design/` (it already describes the target).

## Investigation log

### Map of the territory

- `crates/pallets/storage-provider/src/types.rs:230-244` `Member<T>` {account, role, depositor, deposit}; `:246-279` `Bucket<T>`, `members` at `:251`.
- `crates/pallets/storage-provider/src/lib.rs:83` `STORAGE_VERSION = 1`; `:180-182` `MaxMembers`; `:227` `MaxBucketsPerMember`; `:299-303` `Buckets` (`#[pallet::unbounded]`, keep it: `BucketSnapshot` has a `BitVec`); `:373-381` `MemberBuckets`; `:559,568` events `MemberSet`/`MemberRemoved`; `:840-863` member errors (`MaxMembersReached` at `:849`); `:988` `TooManyBucketsForMember`; `:1375-1399` `delete_bucket` (weight `delete_bucket(T::MaxMembers::get())`, refund by `member_count`); `:1548-1576` `set_member`/`remove_member` extrinsics.
- `ensure_admin` callers: `crates/pallets/storage-provider/src/lib.rs:1388,1468,1491,1535,1718,2465`, `crates/pallets/storage-provider/src/impls/agreements.rs:178`. `ensure_writer_or_admin` callers: `crates/pallets/storage-provider/src/lib.rs:2107` (checkpoint), `:2203` (extend_checkpoint).
- `crates/pallets/storage-provider/src/impls/members.rs:9-18` `ensure_admin`; `:24-41` `locate_member` (single pass, returns idx, is_admin, admin_count); `:43-45` `is_member`; `:49-61` `is_authorized` (member OR any agreement owner via `StorageAgreements::iter_prefix`, TODO cites #299 but is about agreement owners); `:66-76` `is_authorized_for_private`; `:78-87` `ensure_writer_or_admin`; `:91-100` `remove_from_member_index`; `:106-157` `set_member_internal`; `:163-191` `remove_member_internal`.
- `crates/pallets/storage-provider/src/impls/buckets.rs:12-24` `remove_bucket_internal` (loops all members); `:41-102` `create_bucket_internal`.
- `crates/pallets/storage-provider/src/impls/deposits.rs:18-23` `member_footprint` = 1 item, `Member` MEL + `BucketId` MEL; `:33-49` `bucket_footprint` includes `one_member`.
- `crates/pallets/storage-provider/src/impls/challenges.rs:52` reads bucket; `:118` `is_authorized_for_private`; `:126` `is_authorized`.
- `crates/pallets/storage-provider/src/impls/queries.rs:158-185` `query_bucket_info` maps `bucket.members`.
- `crates/pallets/storage-provider/src/runtime_api.rs:136-166` `BucketMemberResponse`, `BucketResponse`; `:247-249` `#[api_version(2)]`; `:263` `bucket_info`.
- `crates/pallets/storage-provider/src/impls/try_state.rs:50-55` deposit sums over `bucket.members`; `:82-85` empty `MemberBuckets` check; `:200-268` `check_buckets_and_membership` forward/reverse index checks.
- `crates/pallets/storage-provider/src/benchmarking.rs:504` `set_bucket_member`; `:519` `remove_bucket_member`; `:565-586` `delete_bucket(m)`; `:213` and `:855,906` mutate `Buckets` directly (primary providers only).
- `crates/pallets/storage-provider/src/weights.rs:264-357,1012-1105` weight fns and proof comments for member calls.
- `crates/pallets/storage-provider/src/migrations.rs` (`pub mod v1;`), `crates/pallets/storage-provider/src/migrations/v1.rs:1-30` doc, `:100-120` old layouts, `:300-306` `MigrateV0ToV1` alias.
- `crates/pallets/storage-provider/src/mock.rs:99` `MaxMembers = ConstU32<100>`.
- `crates/pallets/storage-provider/precompiles/src/lib.rs:233-242` `deleteBucket` charges `delete_bucket(MaxMembers)`.
- `runtimes/web3-storage-paseo/src/storage.rs:91,99`, `runtimes/web3-storage-local/src/storage.rs:83,91` `MaxMembers=100`, `MaxBucketsPerMember=1000`.
- `runtimes/web3-storage-paseo/src/lib.rs:178` spec 5_003, `:269` `SingleBlockMigrations = migrations::Migrations`, `:792-793` `bucket_info` impl; `runtimes/web3-storage-local/src/lib.rs:175` spec 4_020, `:265` no migrations, `:788-789` `bucket_info` impl.
- `runtimes/web3-storage-paseo/src/migrations.rs` tuple ends with `MigrateV0ToV1<Runtime, crate::Balances>`.
- Off-chain readers of `Bucket.members`: `provider-node/src/membership.rs:53-79,137-142`; `clients/storage/src/admin.rs:470-500`; `packages/storage/src/buckets.ts:75-88`; `user-interfaces/provider/src/lib/chain-client.ts:443`; `user-interfaces/explorer/src/lib/explorer-client.ts:293`; `examples/papi/support.ts:35-44`.
- Off-chain readers of `MemberBuckets` (unchanged in this plan): `packages/storage/src/buckets.ts:92-101`, `packages/sdk/src/web3-storage.ts:150`, `clients/storage/src/substrate.rs:524-545`, `user-interfaces/s3-ui/src/lib/s3-client.ts:230`.
- Runtime API call patterns: Rust `provider-node/src/subxt_client.rs:465-476` (`storage_subxt::api::runtime_apis().storage_provider_api().<fn>(..).unvalidated()` then `.runtime_apis().call`); TS `packages/storage/src/providers.ts:91` (`api.apis.StorageProviderApi.<fn>(...)`), provider UI unsafe API `user-interfaces/provider/src/lib/chain-client.ts:56`.
- Bindings: `justfile:271-285` `subxt-codegen`; PAPI metadata in `packages/papi/.papi/` (descriptors, metadata, polkadot-api.json).
- Tests touching members: `crates/pallets/storage-provider/src/tests/{bucket.rs (11 hits), member_buckets.rs (9), agreement.rs (4), try_state.rs (4), migration_v1.rs (2), genesis.rs, error_paths.rs, runtime_api.rs}`; off-chain: `provider-node/tests/coordinators/membership.rs`, `crates/providers/http/tests/auth_integration.rs`, `clients/storage/tests/admin_integration.rs`, `examples/papi/e2e/06-bucket-membership-acl.ts`, `user-interfaces/drive-ui/e2e/integration/drive-create.spec.ts`.

### What exists vs. what's missing

- Present: per-member storage deposit (`crates/pallets/storage-provider/src/impls/members.rs:127-132`) - issue consideration 1 is already done.
- Present: design text for the target (`docs/design/scalable-web3-storage-implementation.md:565-617,1729-1735,1968-2103`), landed in #316 (commit fdf4a5bf, 2026-11-30).
- Missing: `BucketMembers`, `member_count`, `admin_count`, `bucket_members`, `TooManyMembers`, `BucketHasMembers`. Proof: `grep -rn "BucketMembers\|member_count\|admin_count\|TooManyMembers\|BucketHasMembers" crates/pallets/storage-provider/src` returns only `member_count` as a local in `crates/pallets/storage-provider/src/lib.rs:1396`.
- Missing: off-chain callers of the `bucket_info` runtime API. Proof: `grep -rn "bucket_info\b\|bucketInfo" --include=*.rs --include=*.ts` outside the pallet hits only runtimes' impls and `clients/storage/src/admin.rs:470 get_bucket_info` (which reads storage, not the API).
- GitHub: `gh-axi search issues "BucketMembers"` → only #299.

### How it works today

- Auth: every extrinsic loads `Bucket` (whole struct incl. members) and scans `members`. `set_member_internal` runs inside `Buckets::try_mutate`, calls `ensure_admin`, then `locate_member` to find target + admin count, pushes/updates, adds `MemberBuckets` entry, emits `MemberSet`.
- Deposits: each `Member` carries its own ticket (`T::StorageDeposit`), held on the admin that added it; released on remove or bucket delete. `try_state` sums tickets per account and compares to the hold.
- `delete_bucket`: admin; no agreements; no pending challenges; drops every member ticket and reverse-index entry; weight linear in member count with refund.
- Provider auth: `ChainMembershipResolver::fetch_access` (`provider-node/src/membership.rs:49-134`) fetches `Buckets` via subxt, maps `members` to `Member`, caches `BucketAccess`; invalidated by `BucketMembershipChanged` from `MemberSet`/`MemberRemoved` events.

### Findings & gotchas

- v0.5.3-paseo (spec 5_003, live PreviewNet) contains storage version 1 (`git merge-base --is-ancestor d6e6a520 v0.5.3-paseo` true). Users may have created buckets with members, so v2 migration must move real data. Memory note "deployed = 4_001" is stale.
- The v1 struct layout for the migration is exactly `crates/pallets/storage-provider/src/types.rs:233-279` today (same field order).
- `ensure_admin` is called inside `Buckets::try_mutate` closures; after the change it reads `BucketMembers` inside the closure - fine.
- `is_authorized` (`crates/pallets/storage-provider/src/impls/members.rs:55`) has a TODO citing #299 for the unrelated agreement-owner scan. Closing #299 leaves that TODO pointing at a closed issue; re-point it (needs a new issue - ask the user).
- `MaxEncodedLen` on `Member` stays (used by footprint).
- `docs/site/` needs no update: no `docs/design/` edit.

### Dead-ends & rejected approaches

- Paged / lazy bucket deletion: design picked the only-member rule; no cursor state needed.
- Dropping `MemberBuckets`: off-chain SDK, Rust client and s3-ui read it; design keeps it (reshaped). User chose to keep it unchanged here.
- `#[changed_in(3)]` for `bucket_info`: no off-chain caller, clients regenerate; adds noise.

### Where to start building

1. `crates/pallets/storage-provider/src/types.rs:230-279` (types), then `crates/pallets/storage-provider/src/lib.rs:373` (add `BucketMembers` next to `MemberBuckets`).
2. `crates/pallets/storage-provider/src/impls/members.rs` (rewrite), `crates/pallets/storage-provider/src/impls/buckets.rs`, `crates/pallets/storage-provider/src/impls/deposits.rs`.
3. Fix call sites listed above; `cargo test -p pallet-storage-provider`.

### Open questions

- Re-pointing the `is_authorized` TODO (`crates/pallets/storage-provider/src/impls/members.rs:55`) needs a new issue number from the user.
- `bucket_members` limit clamp: follow the convention used by `query_providers` in `crates/pallets/storage-provider/src/impls/queries.rs` (check it at implementation time).
- PAPI descriptor regeneration command: check `packages/papi/package.json` scripts.
