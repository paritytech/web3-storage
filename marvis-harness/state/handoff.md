# HANDOFF: /marvis-exec → /marvis-verify

- Task: t12 - `AgreementOwners` reverse index replaces the agreement-owner scan in `is_authorized`.
- Done: storage item, maintenance on create/remove/transfer, point-read `is_authorized`, try_state check, v2 migration backfill; 423 pallet tests pass, clippy clean.
- Key decisions:
  - Count per (bucket, owner), not a set: one owner can own several agreements on a bucket.
  - Semantics unchanged: replica owners keep the authorized tier.
- Open / watch:
  - `AgreementOwners` is not in `docs/design/`; flag to the design owner (eskimor), no design edit made.
  - Metadata changed after t7: subxt and PAPI bindings need regeneration in their own commit.
  - Challenge extrinsics need re-benching (extra storage read); `MigrateV1ToV2` weight grows with agreements.
  - t5 has a note: its late-added backfill criterion is carried by t12.
- Next: /marvis-verify.
