// SPDX-License-Identifier: GPL-3.0-only

//! Node startup and runtime orchestration.

use crate::{
    agreement_claims_job,
    chain_connection::{self, ChainHandle},
    chain_follower::SubxtChainFollower,
    chain_state_coordinator::ChainStateCoordinator,
    cli::{Cli, DEFAULT_PROVIDER_ID},
    membership::{BlockEventInvalidations, ChainMembershipResolver},
    metrics,
    storage::{chain_mismatch_message, open_storage},
    subxt_client::SubxtChainClient,
    BackendGcStorage, BlockEventGcSource, ChainStateCoordinatorHandle, ChallengeResponder,
    ChallengeResponderConfig, ChallengeResponderHandle, ReplicaSyncCoordinator,
    ReplicaSyncCoordinatorConfig, ReplicaSyncCoordinatorHandle, StorageProofSource,
};
use clap::Parser;
use provider_auth::Authenticator;
use provider_events::{BlockEvent, BlockEventRx, BlockEventTx, EVENT_CHANNEL_CAPACITY};
use provider_garbage_collector::{GcCoordinator, GcCoordinatorConfig, GcCoordinatorHandle};
use provider_http::{create_router, server::ServeConfig, ProviderDeps, ProviderState};
use provider_storage::backend::rocksdb::MAX_OPEN_FILES;
use provider_types::ChainClientError;
use sp_core::crypto::{AccountId32, Ss58Codec};
use sp_core::H256;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, watch};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

/// Soft limit on open file descriptors (`RLIMIT_NOFILE`) under default
/// systemd and shell settings.
const DEFAULT_DESCRIPTOR_LIMIT: usize = 1024;

/// Descriptors for the chain connection, replica fetches, the metrics
/// endpoint and the standard streams.
const DESCRIPTOR_RESERVE: usize = 128;

const _: () = assert!(
    ServeConfig::DEFAULT_MAX_CONNECTIONS + MAX_OPEN_FILES as usize + DESCRIPTOR_RESERVE
        <= DEFAULT_DESCRIPTOR_LIMIT,
    "HTTP connections and RocksDB files exceed the default descriptor limit"
);

/// Parse CLI arguments, initialize the node, and run the server.
pub async fn run() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                "storage_provider_node=debug,provider_garbage_collector=debug,provider_http=debug,tower_http=debug".into()
            }),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    let cli = Cli::parse();

    // One chain connection for the whole node, published through a watch
    // channel. The chain-state coordinator owns the sender and rebuilds the
    // connection on loss or stall; every consumer (HTTP auth, the signing
    // client, coordinators) borrows the current handle from the receiver.
    let transport = cli.rpc.chain_transport()?;
    let (chain_tx, chain_rx) = watch::channel::<Option<ChainHandle>>(None);
    // Per-block event fan-out from the chain-state coordinator to the
    // background coordinators.
    let (events_tx, _) = broadcast::channel::<BlockEvent>(EVENT_CHANNEL_CAPACITY);

    // Connect first: the store is checked against the chain when it opens,
    // and auth lookups and the multiaddr sync need the connection.
    let connect_timeout = Duration::from_secs(cli.rpc.chain_connect_timeout);
    let handle = chain_connection::connect(&transport, connect_timeout).await?;
    let genesis_hash = H256(handle.api.genesis_hash().0);
    let storage = open_storage(&cli.storage, genesis_hash)?;
    chain_tx.send_replace(Some(handle));

    // The provider identity, resolved once: the sr25519 submission account
    // derived from the seed (whatever the signing scheme), else --provider-id.
    let seed = cli.key.load_seed()?;
    let provider_id = match &seed {
        Some(seed) => ProviderState::provider_id_from_seed(seed)?,
        None => cli
            .key
            .provider_id
            .clone()
            .unwrap_or_else(|| DEFAULT_PROVIDER_ID.to_string()),
    };

    // Membership-based auth over the chain's bucket member sets, resolved
    // through the shared watch connection. Subscribed here rather than after
    // the chain-state coordinator starts, so the cache cannot miss the
    // bootstrap `Resubscribed` the coordinator broadcasts on first connect.
    // The node's account serves the resolver's replica lookups and the
    // authenticator's operator self-auth. Both stay off when the provider id
    // is not an SS58 account (the placeholder default).
    let provider_account = AccountId32::from_ss58check(&provider_id).ok();
    let resolver = ChainMembershipResolver::new(chain_rx.clone(), provider_account.clone());
    // Incoherent, not unsafe - warn rather than clamp an explicit choice.
    if cli.auth.auth_max_stale <= cli.auth.auth_cache_ttl {
        tracing::warn!(
            "--auth-max-stale ({}s) is below --auth-cache-ttl ({}s): a cached member set \
             will never be served once the chain is unreachable",
            cli.auth.auth_max_stale,
            cli.auth.auth_cache_ttl
        );
    }
    let mut authenticator = Authenticator::new(resolver)
        .with_ttl(Duration::from_secs(cli.auth.auth_cache_ttl))
        .with_max_skew(Duration::from_secs(cli.auth.auth_max_skew))
        .with_max_stale(Duration::from_secs(cli.auth.auth_max_stale))
        .with_max_entries(cli.auth.auth_cache_max_entries)
        .with_invalidations(BlockEventInvalidations::new(events_tx.subscribe()));
    if let Some(account) = provider_account {
        authenticator = authenticator.with_provider_account(account);
    }
    let auth = Arc::new(authenticator);
    tracing::info!(
        "Auth: membership cache_ttl={}s, max_stale={}s, max_skew={}s, max_entries={}",
        cli.auth.auth_cache_ttl,
        cli.auth.auth_max_stale,
        cli.auth.auth_max_skew,
        cli.auth.auth_cache_max_entries
    );

    // With the exporter off, nothing is recorded.
    let http_metrics = cli
        .prometheus
        .listen_addr()
        .and_then(|addr| metrics::serve(addr, storage.clone()));

    let deps = ProviderDeps {
        storage,
        auth,
        version: crate::VERSION,
    };

    // Resolve provider identity
    let state = match &seed {
        Some(seed) => {
            let state = ProviderState::with_seed_scheme(deps, seed, cli.key.key_scheme)?;
            tracing::info!(
                "Signing enabled for account: {} (scheme: {:?})",
                state.provider_id(),
                cli.key.key_scheme
            );
            state
        }
        None => {
            tracing::warn!(
                "No --keyfile set, using --provider-id without signing: {}",
                provider_id
            );
            ProviderState::with_provider_id(deps, provider_id)
        }
    }
    .with_read_limits(cli.read_limits)
    .with_metrics(http_metrics.clone());

    // The signing chain client shared by every coordinator: one signer (the
    // provider's own account) over the shared watch connection; coordinators
    // each get a cheap clone. Requires a signing key, so this is only
    // available when a seed was provided. The node stops if the client
    // cannot sign as `provider_id`, because it could not answer challenges.
    let chain_client = match &seed {
        Some(seed) => Some(SubxtChainClient::new(
            chain_rx.clone(),
            seed,
            state.provider_id(),
        )?),
        None => None,
    };

    // The /delete frozen check reads chain state through the same client;
    // nodes without one skip the check.
    let state = Arc::new(
        state.with_frozen_check(
            chain_client
                .as_ref()
                .map(|c| Arc::new(c.clone()) as Arc<dyn provider_http::FrozenBucketCheck>),
        ),
    );

    // Subscribe the coordinators before the follower starts, so none of them
    // can miss the initial `Resubscribed` bootstrap event.
    let replica_events = events_tx.subscribe();
    let challenge_events = events_tx.subscribe();
    let gc_events = events_tx.subscribe();

    let follower = Arc::new(SubxtChainFollower::new(
        transport,
        connect_timeout,
        chain_tx,
        genesis_hash,
    ));
    let chain_state_handle = start_chain_state_coordinator(follower, events_tx, state.clone());
    // Optional: replica sync that fails to start does not stop the node.
    let _replica_sync_handle =
        start_replica_sync_coordinator(&cli, chain_client.as_ref(), replica_events, state.clone())
            .await;
    let challenge_responder_handle =
        start_challenge_responder(&cli, chain_client.as_ref(), challenge_events, state.clone());
    let _gc_handle = start_gc_coordinator(&cli, chain_client.as_ref(), gc_events, state.clone());

    // Sync the on-chain multiaddr. Runs only with a signing key. Advertise the
    // public multiaddr when configured, otherwise derive one from the bind
    // address.
    if let Some(chain_client) = &chain_client {
        chain_client
            .sync_multiaddr(
                state.provider_id(),
                &cli.rpc.bind_addr,
                cli.rpc.public_multiaddr.as_deref(),
            )
            .await;
        if let Some(interval) = cli.agreement_claims.interval() {
            agreement_claims_job::start(chain_client.clone(), interval);
        }
    }

    tracing::info!("Starting storage provider node on {}", cli.rpc.bind_addr);

    let listener = tokio::net::TcpListener::bind(&cli.rpc.bind_addr).await?;
    let app = create_router(state, cli.rpc.cors_allowed_origins.as_deref());
    let serve_config = ServeConfig {
        trusted_proxies: cli.rpc.trusted_proxies.clone(),
        metrics: http_metrics,
        ..Default::default()
    };
    // The chain-state coordinator stops only on a chain mismatch or a panic,
    // the challenge responder only on a panic; each ends the node. A node that
    // keeps signing without answering challenges risks its stake.
    let storage_path = &cli.storage.storage_path;
    tokio::select! {
        result = provider_http::server::serve(listener, app, serve_config) => { result?; }
        error = chain_state_fatal_error(chain_state_handle, storage_path) => return Err(error),
        error = challenge_responder_stopped(challenge_responder_handle) => return Err(error),
    }

    Ok(())
}

/// Resolves with the error that stopped the chain-state coordinator, or never
/// when there is no coordinator.
async fn chain_state_fatal_error(
    handle: Option<ChainStateCoordinatorHandle>,
    storage_path: &Path,
) -> Box<dyn std::error::Error> {
    match handle {
        Some(handle) => match handle.fatal_error().await {
            Ok(ChainClientError::ChainMismatch {
                expected,
                connected,
            }) => chain_mismatch_message(expected, connected, storage_path).into(),
            Ok(e) => e.into(),
            Err(e) => e.into(),
        },
        None => std::future::pending().await,
    }
}

/// Resolves when the challenge responder ends; never without a responder.
async fn challenge_responder_stopped(
    handle: Option<ChallengeResponderHandle>,
) -> Box<dyn std::error::Error> {
    match handle {
        Some(handle) => match handle.finished().await {
            Ok(()) => "challenge responder stopped".into(),
            Err(e) => format!("challenge responder failed: {e}").into(),
        },
        None => std::future::pending().await,
    }
}

/// Start the chain-state coordinator, which keeps
/// `chain_state.current_anchor_block` and `chain_state.provider_info` in sync
/// with the chain, and broadcasts bucket-membership changes on the
/// block-event fan-out, which the auth membership cache drains.
///
/// Returns `None` only when the provider id isn't a valid account. The
/// coordinator itself never fails to start: it connects in the background and
/// retries with a backoff if the chain is unreachable, so `current_anchor_block`
/// is populated as soon as the chain comes up.
fn start_chain_state_coordinator(
    follower: Arc<dyn provider_coordinator::ChainFollower>,
    events_tx: BlockEventTx,
    state: Arc<ProviderState>,
) -> Option<ChainStateCoordinatorHandle> {
    let provider_account = match sp_runtime::AccountId32::from_str(state.provider_id()) {
        Ok(a) => a,
        Err(e) => {
            tracing::warn!(
                "chain-state coordinator: invalid provider SS58 '{}': {e:?}",
                state.provider_id()
            );
            return None;
        }
    };

    let coordinator = ChainStateCoordinator::new(
        follower,
        provider_account,
        state.chain_state().clone(),
        events_tx,
    );

    tracing::info!("Chain-state coordinator started (retries until the chain is reachable)");
    Some(coordinator.start())
}

/// Start the GC coordinator, which physically erases pruned/torn-down data
/// once on-chain liability has passed and keeps bucket quotas synced from
/// agreements. Chainless nodes (no signing key/connection) run without it:
/// nothing can be checkpointed or challenged, so stashes simply persist.
fn start_gc_coordinator(
    cli: &Cli,
    chain_client: Option<&SubxtChainClient>,
    events_rx: BlockEventRx,
    state: Arc<ProviderState>,
) -> Option<GcCoordinatorHandle> {
    let chain_client = chain_client?.clone();

    let config = GcCoordinatorConfig {
        scan_interval: Duration::from_secs(cli.garbage_collector.gc_scan_interval),
    };
    let gc_coordinator = GcCoordinator::new(
        config,
        Arc::new(BackendGcStorage(state.storage().clone())),
        Arc::new(chain_client),
    );
    tracing::info!(
        scan_interval_secs = cli.garbage_collector.gc_scan_interval,
        "GC coordinator started"
    );
    Some(gc_coordinator.start(Box::new(BlockEventGcSource(events_rx))))
}

async fn start_replica_sync_coordinator(
    cli: &Cli,
    chain_client: Option<&SubxtChainClient>,
    events_rx: BlockEventRx,
    state: Arc<ProviderState>,
) -> Option<ReplicaSyncCoordinatorHandle> {
    if !cli.replica_sync.enable_replica_sync {
        return None;
    }

    let chain_client = match chain_client {
        Some(c) => c.clone(),
        None => {
            tracing::error!("Replica sync coordinator needs --keyfile. Skipping.");
            return None;
        }
    };

    let config = ReplicaSyncCoordinatorConfig {
        poll_interval: Duration::from_secs(cli.replica_sync.replica_poll_interval),
        sync_timeout: Duration::from_secs(cli.replica_sync.replica_sync_timeout),
        max_concurrent_syncs: cli.replica_sync.replica_max_concurrent,
        auto_confirm: true,
    };

    let coordinator = ReplicaSyncCoordinator::new(
        config,
        state.storage().clone(),
        state.provider_id().to_string(),
        Box::new(chain_client),
        state.signer().cloned().map(|signer| signer as _),
    );

    match coordinator.start(events_rx, None).await {
        Ok(handle) => {
            tracing::info!("Replica sync coordinator started");
            Some(handle)
        }
        Err(e) => {
            tracing::error!("Failed to start replica sync coordinator: {}", e);
            None
        }
    }
}

/// Start the challenge responder for a node with a signing key. Without a
/// signing key the node signs no commitments, so it has no challenges to
/// answer.
fn start_challenge_responder(
    cli: &Cli,
    chain_client: Option<&SubxtChainClient>,
    events_rx: BlockEventRx,
    state: Arc<ProviderState>,
) -> Option<ChallengeResponderHandle> {
    let chain_client = chain_client?;

    let params = &cli.challenge_responder;
    let config = ChallengeResponderConfig {
        poll_interval: Duration::from_secs(params.challenge_poll_interval),
        read_timeout: Duration::from_secs(params.challenge_read_timeout),
        scan_timeout: Duration::from_secs(params.challenge_scan_timeout),
        proof_timeout: Duration::from_secs(params.challenge_proof_timeout),
        retry_interval: Duration::from_secs(params.challenge_retry_interval),
        ..ChallengeResponderConfig::new(chain_client.account())
    };

    let responder = ChallengeResponder::new(
        config,
        Arc::new(StorageProofSource::new(state.storage().clone())),
        Box::new(chain_client.clone()),
    );

    let handle = responder.start(events_rx, None);
    tracing::info!("Challenge responder started for {}", state.provider_id());
    Some(handle)
}
