
## t1 - BucketMembers storage and point-read membership checks

Done:
- `Bucket.members` replaced by `member_count` and `admin_count`; `Member.account` removed; `BucketMembers` double map added (`crates/pallets/storage-provider/src/lib.rs`).
- `ensure_admin`, `ensure_writer_or_admin`, `is_member`, `is_authorized` take `bucket_id` and do one `BucketMembers` read; `locate_member` removed (`crates/pallets/storage-provider/src/impls/members.rs`).
- `set_member_internal` / `remove_member_internal` maintain both counters; `MaxMembersReached` renamed `TooManyMembers`, checked against `member_count`.
- `create_bucket_internal` writes the admin entry and counters (`src/impls/buckets.rs`); footprints updated (`src/impls/deposits.rs`).
- Transitional, to keep the crate compiling and tests green: `remove_bucket_internal` drains `BucketMembers` by prefix (t2 replaces it), `query_bucket_info` lists members by prefix (t3), `try_state` iterates `BucketMembers` (t4).
- Deviation from plan: `member_footprint` stays 1 item (plan said 2). The `MemberBuckets` entry is shared per account, and the pinned test and flat mock price assume 1. Bytes now add the account key size, which was in the old `Member`.

Tests: new in `src/tests/bucket.rs` (`member_counters_follow_every_role_transition`, `rejected_member_changes_leave_the_counters_unchanged`, `set_member_at_the_member_cap_fails_and_changing_a_role_still_works`, `roles_do_not_leak_between_buckets`); existing tests moved to `BucketMembers` / counters.
Red: compile errors (`BucketMembers`, `member_count`, `admin_count`, `TooManyMembers` missing). Green: 400 passed, baseline 396 passed, 0 failed.
Run: `cargo test -p pallet-storage-provider`; `cargo clippy -p pallet-storage-provider --all-targets --all-features -- -D warnings`; `SKIP_WASM_BUILD=1 cargo check -p storage-parachain-runtime -p storage-paseo-runtime -p pallet-storage-provider-precompile`.

Current: t1 done; t2, t3, t5 ready.
Next: t2 (delete_bucket only-member rule), t3 (runtime API), t5 (migration).

## t2 - delete_bucket only-member rule, constant weight

Done:
- `delete_bucket` requires `member_count == 1` (`BucketHasMembers` otherwise), keeps the agreement and pending-challenge checks, returns plain `DispatchResult`.
- `remove_bucket_internal` takes the caller and removes only that `BucketMembers` and `MemberBuckets` entry; releases member and bucket deposits.
- `WeightInfo::delete_bucket()` has no parameter in the pallet, both runtimes and the precompile; placeholder weight marked `// TODO: needs re-benchmarking`; benchmark has no `m`.
- Tests: new `delete_bucket_rejects_a_bucket_with_other_members`; rewrote `delete_bucket_refunds_the_creator_and_the_last_member_depositor` and `member_buckets_index_on_bucket_delete` for the new rule.
- Red run: new test failed (delete succeeded with 2 members); green: 401 passed.

Current: none.
Next: t3, t5 (ready).
Run: `cargo test -p pallet-storage-provider`; `cargo clippy -p pallet-storage-provider -p pallet-storage-provider-precompile --all-targets --all-features -- -D warnings`.

## t3 - bucket_info counts and paged bucket_members

Done:
- `BucketResponse` has `member_count` and `admin_count`; `BucketMemberResponse` removed (`crates/pallets/storage-provider/src/runtime_api.rs`).
- `bucket_members(bucket_id, start_after, limit)` runtime API, api_version 3, limit clamped to new `MAX_BUCKET_MEMBERS_PAGE` (256), same pattern as `MAX_CHALLENGE_CANDIDATES`.
- `query_bucket_members` in `crates/pallets/storage-provider/src/impls/queries.rs` resumes with `iter_prefix_from` on the hashed key of `start_after`.
- Both runtimes implement `bucket_members`.
- Tests added in `crates/pallets/storage-provider/src/tests/runtime_api.rs`: `bucket_members_pages_through_every_member_once`, `bucket_members_returns_roles_and_respects_limit`; `query_bucket_info_returns_data` checks the counts.
- Run: `cargo test -p pallet-storage-provider` (403 pass), clippy clean, `SKIP_WASM_BUILD=1 cargo check -p storage-paseo-runtime -p storage-parachain-runtime` clean.

Current: none.
Next: t4, t5 (ready), then t6.

## t4 - try_state over BucketMembers

Done:
- `check_buckets_and_membership` (`crates/pallets/storage-provider/src/impls/try_state.rs`) now compares `member_count` and `admin_count` with the `BucketMembers` entries, requires `admin_count >= 1` and `member_count <= MaxMembers`, and rejects entries of a missing bucket.
- Deposit sums and forward/reverse `MemberBuckets` checks were already in place from earlier tasks.
- Tests added in `crates/pallets/storage-provider/src/tests/try_state.rs`: `try_state_detects_member_counter_corruption` (red before the change), `try_state_detects_removed_member_entry`, `try_state_detects_member_entry_without_bucket` (already caught by existing checks, kept as regression tests).
- Command: `cargo test -p pallet-storage-provider`; clippy and fmt clean.

Current: none.

Next: t5 (migration v1 to v2), t6.

## t5 - migration v1 to v2

Done:
- New `crates/pallets/storage-provider/src/migrations/v2.rs`: v1 layouts, `InnerMigrateV1ToV2` (translates every bucket, writes one `BucketMembers` entry per member with unchanged role, depositor and ticket, sets `member_count` and `admin_count`), `MigrateV1ToV2` as `VersionedMigration<1, 2>`. `pre_upgrade`/`post_upgrade` compare member totals and ticket sums and run `do_try_state`.
- `STORAGE_VERSION` is 2 (`crates/pallets/storage-provider/src/lib.rs`); `pub mod v2` in `crates/pallets/storage-provider/src/migrations.rs`.
- Paseo tuple (`runtimes/web3-storage-paseo/src/migrations.rs`) ends with `MigrateV1ToV2<Runtime>` after `MigrateV0ToV1`.
- Tests: `crates/pallets/storage-provider/src/tests/migration_v2.rs` (`moves_every_member_and_sets_the_counters` red before, `does_nothing_on_a_version_2_chain`). `migration_v1` tests pass unchanged.
- Command: `cargo test -p pallet-storage-provider`; 408 pass. Clippy clean with and without `try-runtime`; paseo runtime checks with and without `try-runtime`.

Current: none.

Next: t6 (benchmarks, placeholder weights, runtime config, spec_version bump).

## t7 - regenerate bindings

Done:
- Ran with t6 ignored on request. Built the paseo runtime (`just build-paseo-runtime`), started a dev chain from `scripts/build-paseo-chain-spec.sh` with `.bin/polkadot-omni-node` on port 2222, then stopped it.
- `just subxt-codegen` updated `crates/storage-subxt/metadata/storage_paseo_runtime.scale` and `crates/storage-subxt/src/storage_paseo_runtime.rs`.
- `pnpm papi update parachain` in `packages/papi` updated `.papi/metadata/parachain.scale`, `.papi/polkadot-api.json` and the generated descriptors.
- Both metadata files contain `BucketMembers` and `bucket_members`; `cargo check -p storage-subxt` passes.
- Changes are uncommitted; no hand edits.

Current: none.

Next: t8, t9. Regenerate the bindings if t6 changes the runtime interface or spec_version.

## t8 - provider-node and Rust client read members through bucket_members

Done:
- `provider-node/src/membership.rs`: `fetch_members` pages the `bucket_members` runtime API (page 256, until a short page); `fetch_access` still reads `Buckets` for visibility and existence. Removed `member_roles` and its unit test (no `Bucket.members` to convert).
- `clients/storage/src/substrate.rs`: `fetch_bucket_members`; `clients/storage/src/admin.rs` `get_bucket_info` uses it.
- Baseline: provider-node and storage-client did not compile against the regenerated bindings (`Bucket.members`, `Member.account` removed). That was the red state.
- Tests: `cargo test -p storage-provider-node -p provider-http -p storage-client` all pass; clippy `-D warnings` clean.
- Live on `just start-e2e-chain` with a fresh provider DB: `just e2e-single 12` 16/16 (12.13 Reader on a private bucket added after creation is authorized); `cargo test -p storage-client --test admin_integration` 4/4. Services stopped.

Current: none. Changes are uncommitted.

Next: t9.

## t9 - TS SDK, provider UI, explorer and examples read members through bucket_members

Done:
- `packages/storage/src/buckets.ts`: new `getBucketMembers` pages `bucket_members` (page 256, until a short page); `getBucketInfos` uses it per existing bucket.
- `packages/storage/src/buckets.test.ts`: mock extended; new tests for paging past one page (300 members) and no member read for a missing bucket.
- Provider UI `user-interfaces/provider/src/lib/chain-client.ts` and explorer `user-interfaces/explorer/src/lib/explorer-client.ts` call `getBucketMembers` (explorer passes its block-pinned read options).
- `examples/papi/support.ts`, `sc-coverage.ts`, `sc-token-gated.ts`, `e2e/06-bucket-membership-acl.ts` and `user-interfaces/photos/scripts/photos-flow.ts` read members through `getBucketMembers`.
- Delete flows: only `sc-coverage.ts` deletes a bucket, and it removes Charlie first; no change needed.
- Tests: `pnpm --filter @web3-storage/storage test:unit` 77 pass; typecheck clean for packages/storage, examples/papi, provider (`tsc -b`), explorer (`tsc -b`), photos scripts; provider and explorer unit tests pass.
- Red step: the helper and its tests were written together, so no separate failing run exists.
- Baseline failure: `pnpm lint` in user-interfaces/provider fails because the package has no `eslint.config.*`. Not changed.
- No browser check of the provider UI and explorer bucket pages was run.

Current: none. Changes are uncommitted.

Next: t11 (e2e), t6, t10.

## t11 - end-to-end verification on the dev chain

Done:
- `just start-e2e-chain` (paseo runtime) + `just start-provider rocksdb 3333 <fresh dir>` + `just start-second-provider rocksdb 3334 <fresh dir>`.
- `just e2e`: 16 workflows passed, 0 failed (06 bucket membership ACL 12/12, 09 drive lifecycle 9/9, 10 edge cases 12/12, 12 provider HTTP auth 16/16).
- `pnpm run test:e2e:drive-ui`: 19 passed, including `members.spec.ts` (SS58 validation, duplicate check, add Reader shows a row). First run failed in `user-interfaces/drive-ui/e2e/integration/drive-create.spec.ts:30`, which still read `Bucket.members` from storage; it now reads `getBucketMembers` from the SDK. Uncommitted.
- `pnpm run test:e2e:provider`: 16 passed. `pnpm run test:e2e:explorer`: 4 passed.
- s3-ui: no Playwright suite exists. A temporary Playwright spec (deleted afterwards) opened `http://127.0.0.1:5177` as Bob, opened Manage Access on a bucket created through the SDK, added Charlie as Reader, saw the row and `bucket_members` return both members, removed Charlie, saw the row disappear and `bucket_members` return only Bob.
- Playwright Chromium was missing locally; installed with `pnpm exec playwright install chromium`.
- Chain, both providers and the s3-ui dev server are stopped (pgrep empty).

Current: none.

Next: commit the drive-create spec fix; t6 and t10 remain.

## verify pass 1 - all done tasks (t1-t5, t7-t9, t11)

Scope: diff `dev...HEAD` (48 files: pallet, runtimes, precompile, storage-subxt, papi descriptors, packages/storage, provider-node, clients/storage, examples/papi, drive-ui/provider/explorer/photos). Layers: direct (cargo, vitest), dependents (full workspace, all UI builds), end-to-end (`just e2e`, Playwright for drive-ui, provider, explorer).

Result: every acceptance criterion of t1-t5, t7-t9 and t11 passes. No task status changed. Two `just e2e` failures were caused by the Mac entering sleep during the run and passed on rerun (details below).

Evidence (repo root unless stated):

- `cargo +nightly fmt --all -- --check` exit 0; `taplo format --check --config .config/taplo.toml` exit 0; `zepter run --config .config/zepter.yaml` exit 0.
- `cargo clippy --all-targets --all-features --workspace -- -D warnings` exit 0.
- `cargo test --workspace` exit 0: 58 `test result: ok` lines, 0 `FAILED`. pallet-storage-provider: `test result: ok. 408 passed; 0 failed`. Named tests ok: `tests::bucket::member_counters_follow_every_role_transition`, `tests::bucket::set_member_at_the_member_cap_fails_and_changing_a_role_still_works`, `tests::bucket::delete_bucket_rejects_a_bucket_with_other_members`, `tests::runtime_api::bucket_members_pages_through_every_member_once`, `tests::try_state::try_state_detects_member_counter_corruption`, `tests::migration_v2::moves_every_member_and_sets_the_counters`.
- Static checks (t1-t5, t7): `crates/pallets/storage-provider/src/types.rs:251-253` (`member_count`, `admin_count`), `types.rs:233-242` (`Member` without `account`), `lib.rs:376-383` (`BucketMembers` double map, Blake2_128Concat), `impls/members.rs:9-55` (point reads), no `locate_member` or `MaxMembersReached` anywhere; `lib.rs:1390-1406` (`delete_bucket` doc and `BucketHasMembers`), `WeightInfo::delete_bucket()` without parameter in `weights.rs:74`, both runtime weight files and `precompiles/src/lib.rs:235`; `runtime_api.rs:245` `api_version(3)`, `bucket_members` in both runtimes, `MAX_BUCKET_MEMBERS_PAGE` clamp in `impls/queries.rs:189`; `lib.rs:83` `STORAGE_VERSION 2`, `migrations/v2.rs:167` `VersionedMigration<1,2>`, paseo tuple `runtimes/web3-storage-paseo/src/migrations.rs:20`; both `.scale` files contain `BucketMembers` and `bucket_members`; commit `4c00c33a` contains only generated files.
- `pnpm dedupe --check` exit 0; `pnpm run typecheck:packages` exit 0; `pnpm --filter <ui> run build` exit 0 for drive-ui, s3-ui, provider-dashboard, photos, explorer.
- `just test-ui-unit` exit 0: storage 77, core 58, format 34, storage-formats 12, provider 3, explorer 7, drive-ui 12, photos 7 passed.
- Known baseline failure, unchanged: `pnpm --filter provider-dashboard run lint` exit 2, `ESLint couldn't find an eslint.config.* file`. CI does not run it.
- Live run: `just start-e2e-chain`, `just start-provider rocksdb 3333 <fresh dir>`, `just start-second-provider rocksdb 3334 <fresh dir>`.
  - `just e2e` exit 1: `RESULTS: 14 passed, 2 failed, 16 total`. 06 12/12, 10 12/12, 12 16/16. Failures: 08 `Timed out after 120000ms waiting for the next best block`; 09.6 `remove_member: timed out after 180000ms waiting for finalized`. Cause: `pmset -g log` shows `11:40:55 Entering Sleep state due to 'Software Sleep pid=620' 597 secs` and `11:51:02 Maintenance Sleep 951 secs`; the chain and both provider logs have no lines in exactly those windows (#129 at 11:40:56, #130 at 11:50:52; #136 at 11:51:04, #137 at 12:06:54).
  - Rerun under `caffeinate -i -s`: `just e2e-single 08` exit 0, `7 passed, 0 failed`; `just e2e-single 09` exit 0, `9 passed, 0 failed` (9.6 Remove member 2008ms).
  - `cargo test -p storage-client --test admin_integration` exit 0, `4 passed`.
  - `pnpm run test:e2e:drive-ui` exit 0, `19 passed`; `pnpm run test:e2e:provider` exit 0, `16 passed`; `pnpm run test:e2e:explorer` exit 0, `4 passed`.
  - s3-ui browser check (t11 criterion 2) not rerun in this pass; it has no Playwright suite and the throwaway-spec evidence from the t11 exec pass stands.
- Chain and both providers stopped afterwards (`pgrep` empty); fresh provider dirs removed.

Current: none.
Next: /marvis-review. t6 and t10 stay ready.

## verify pass 2 - rerun 08 and 09 on a fresh chain (user request)

Fresh `just start-e2e-chain`, fresh provider dirs on 3333 and 3334, all under `caffeinate -i -s`. 12:19:49 to 12:20:38, no sleep event in `pmset -g log` during the run.
- `just e2e-single 08` exit 0: `08 — Provider Deregistration: 7 passed, 0 failed, 7 total`.
- `just e2e-single 09` exit 0: `09 — Drive Lifecycle: 9 passed, 0 failed, 9 total` (9.6 Remove member 1996ms).
Verdict: the pass-1 failures of 08 and 09.6 were caused by the machine sleeping, not by the change. Services stopped afterwards.

## t12 - AgreementOwners index for the challenger tier

Done:
- `AgreementOwners` double map (bucket id, owner) to the count of that owner's agreements (`crates/pallets/storage-provider/src/lib.rs`); entry removed at zero.
- `add_agreement_owner` / `remove_agreement_owner` (`src/impls/agreements.rs`) called from `insert_agreement`, `remove_agreement` and `transfer_agreement_ownership`; the benchmark agreement helper adds it too (`src/benchmarking.rs`).
- `is_authorized` is now `is_member || AgreementOwners::contains_key` with no scan; the #299 TODO is gone (`src/impls/members.rs`).
- `check_agreement_owners` in try_state compares the index to the counts derived from `StorageAgreements`.
- `MigrateV1ToV2` backfills the index (`src/migrations/v2.rs`).
- Test helpers that write `StorageAgreements` directly (`src/tests/visibility.rs`, three in `src/tests/challenge.rs`) now also call `add_agreement_owner`; assertions unchanged.

Tests: `src/tests/agreement_owners.rs` (5 tests), `backfills_the_agreement_owner_index` in `src/tests/migration_v2.rs`.
Red: compile errors (`AgreementOwners` missing). Green: 423 passed, 0 failed.
Run: `cargo test -p pallet-storage-provider`; clippy with `--all-targets --all-features -- -D warnings` is clean.

Current: t12 done. t6 and t10 remain ready.
Next: regenerate bindings (new storage item changes metadata), re-bench challenge extrinsics (one more read).
