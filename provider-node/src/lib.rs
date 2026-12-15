// SPDX-License-Identifier: GPL-3.0-only

//! # Storage Provider Node
//!
//! Off-chain provider node for scalable Web3 storage.
//!
//! The HTTP API (uploads, downloads, MMR commits, replica sync) lives in the
//! `provider-http` crate. This crate runs it together with the chain-facing
//! coordinators.

pub(crate) mod agreement_claims_job;
pub(crate) mod chain_connection;
pub(crate) mod chain_follower;
pub mod challenge_proofs;
pub mod cli;
pub mod command;
pub(crate) mod event_decoding;
pub mod garbage_collector;
pub mod membership;
pub(crate) mod metrics;
pub(crate) mod runtime_conversions;
pub(crate) mod storage;
pub(crate) mod subxt_client;

/// Version that `--version`, `GET /health` and `GET /info` report: the crate
/// version and the HEAD commit of the checkout that the build used, for
/// example `0.5.2-26d15f5f0ab`. The commit is `unknown` when the build could
/// not read it from git.
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "-", env!("PROVIDER_NODE_COMMIT"));

pub use challenge_proofs::StorageProofSource;
pub use garbage_collector::{BackendGcStorage, BlockEventGcSource};
pub use provider_challenge::{
    self as challenge_responder, ChallengeChainClient, ChallengeError, ChallengeKind,
    ChallengeProofSource, ChallengeResponder, ChallengeResponderConfig, ChallengeResponderHandle,
    ChallengeResponse, ChallengeResponseResult, DetectedChallenge, ProofTarget,
};
/// The chain-state coordinator lives in the `provider-coordinator` crate; keep
/// the old module path working for existing consumers.
pub use provider_coordinator as chain_state_coordinator;
pub use provider_coordinator::{
    refresh_provider_state, sync_constants, ChainState, ChainStateChainClient,
    ChainStateCoordinator, ChainStateCoordinatorHandle, PalletConstants,
};
pub use provider_replica::{
    ReplicaSync, ReplicaSyncChainClient, ReplicaSyncCoordinator, ReplicaSyncCoordinatorConfig,
    ReplicaSyncCoordinatorHandle, SignedSyncRoots, SyncCommand, SyncCoordinatorStatus, SyncDuty,
    SyncResult, SyncRoots, SyncRootsSigner,
};
