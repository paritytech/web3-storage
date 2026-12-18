// SPDX-License-Identifier: Apache-2.0

//! Shared test helpers for integration tests.

use provider_auth::{Authenticator, StaticMembershipResolver};
use provider_http::{create_router, ProviderDeps, ProviderState};
use provider_storage::temp_rocksdb;
use sp_core::crypto::Ss58Codec;
use sp_core::Pair;
use sp_runtime::AccountId32;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use storage_client::substrate::{fetch_current_anchor_block, SubstrateClient};
use storage_client::{
    sign_terms, AdminClient, AgreementTermsOf, ChallengerClient, ClientConfig, DiscoveryClient,
    ProviderAgreement, ProviderClient, ProviderSettings, Signer, StorageUserClient,
};
use storage_primitives::{AgreementTerms, Role};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, MutexGuard};

// ─── Chain endpoint ───────────────────────────────────────────────────────────

/// Default parachain WebSocket endpoint used by `just start-chain`.
pub const CHAIN_WS: &str = "ws://127.0.0.1:2222";

// ─── Chain serialization lock ─────────────────────────────────────────────────

/// Acquire this lock before any test that submits chain extrinsics
/// to avoid error "Priority is too low"
///
pub async fn chain_guard() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    // Initialize tracing once per process
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env()
                .add_directive(tracing::Level::INFO.into()),
        )
        .with_test_writer()
        .try_init();
    LOCK.get_or_init(|| Mutex::new(())).lock().await
}

/// Minimum provider stake: 1000 tokens × 12 decimals.
const MIN_STAKE: u128 = 1_000 * 1_000_000_000_000u128;

// ─── Dev account helpers ──────────────────────────────────────────────────────

/// Derive the SS58 address for a dev account by name ("alice", "bob", …).
///
/// Avoids hardcoding addresses in tests. Derived from the same `//Name` seed the
/// signer uses, so the account and signer always match.
pub fn dev_ss58(name: &str) -> String {
    dev_account(name).to_ss58check()
}

/// The `//Name` secret URI for a dev account name ("alice" -> "//Alice").
fn dev_suri(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => format!("//{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => "//Alice".to_string(),
    }
}

/// Derive the typed `AccountId32` for a dev account by name ("alice", "bob", …).
///
/// Same derivation as [`dev_ss58`], just without the SS58 round-trip — useful for
/// storage queries / parser APIs that take `&AccountId32` directly.
pub fn dev_account(name: &str) -> AccountId32 {
    let signer = Signer::from_seed(&dev_suri(name)).expect("valid dev seed");
    AccountId32::from(signer.keypair().public_key().0)
}

// ─── Chain client config ──────────────────────────────────────────────────────

fn chain_config() -> ClientConfig {
    ClientConfig {
        chain_ws_url: CHAIN_WS.to_string(),
        provider_urls: vec![],
        timeout_secs: 30,
        enable_retries: false,
    }
}

// ─── Common chain setup ───────────────────────────────────────────────────────

/// State created by [`chain_setup`] and shared across each test's lifecycle.
pub struct ChainSetup {
    /// Alice's SS58 address (she is the admin *and* the registered provider).
    pub alice_ss58: String,
    /// Bob's SS58 address (used for member management tests).
    pub bob_ss58: String,
    /// A freshly created bucket owned by Alice.
    pub bucket_id: u64,
}

/// Set up the minimum on-chain state needed to exercise admin, challenger, and
/// discovery clients against an otherwise empty dev chain:
///
/// 1. Registers Alice as a storage provider (skipped when she is already
///    registered — avoids burning an extrinsic on every test rerun).
/// 2. Updates Alice's settings so she is accepting primary agreements.
/// 3. Creates a fresh bucket owned by Alice.
///
/// Returns `None` when the chain is not reachable, allowing callers to skip
/// the test gracefully. Panics if creating the bucket fails on a reachable
/// chain, so a broken setup fails the test instead of skipping it.
pub async fn chain_setup() -> Option<ChainSetup> {
    let alice_ss58 = dev_ss58("alice");
    let bob_ss58 = dev_ss58("bob");

    // ── Register Alice as provider ────────────────────────────────────────────
    let mut provider =
        ProviderClient::new(chain_config(), Signer::from_seed("//Alice").ok()?).ok()?;
    if provider.connect().await.is_err() {
        return None;
    }

    let already_registered = matches!(
        provider.get_provider_info(&dev_account("alice")).await,
        Ok(Some(_))
    );

    let alice_keypair = sp_core::sr25519::Pair::from_string("//Alice", None).unwrap();
    let alice_pubkey = alice_keypair.public().0.to_vec();

    if !already_registered {
        // Idempotent: ignore "already registered" errors so tests survive races.
        let _ = provider
            .register(
                "/ip4/127.0.0.1/tcp/3333".to_string(),
                alice_pubkey,
                MIN_STAKE,
            )
            .await;

        let _ = provider
            .update_settings(ProviderSettings {
                price_per_byte: 1_000_000,
                min_duration: 1,
                max_duration: 1_000_000,
                accepting_primary: true,
                replica_sync_price: None,
                accepting_extensions: true,
                max_capacity: 10 * 1024 * 1024 * 1024, // 10 GiB
                min_agreement_bytes: 0,
            })
            .await;
    }

    // ── Create a fresh bucket as Alice via signed-terms flow ──────────────────
    // Alice is both the provider (signs terms) and the bucket owner (redeems).
    // The chain accepts only the owner's next agreement nonce, and only terms
    // that expire within `RequestTimeout` anchor blocks.
    let mut admin = AdminClient::new(chain_config(), Signer::from_seed("//Alice").ok()?).ok()?;
    if admin.connect().await.is_err() {
        return None;
    }

    let nonce = admin
        .agreement_nonce(&dev_account("alice"))
        .await
        .expect("read Alice's agreement nonce");
    let chain = SubstrateClient::connect(CHAIN_WS)
        .await
        .expect("connect to the chain");
    let at = chain
        .at_current_block()
        .await
        .expect("read the current block");
    let anchor_block = fetch_current_anchor_block(&at)
        .await
        .expect("read the anchor block");

    let terms: AgreementTermsOf = AgreementTerms {
        owner: dev_account("alice"),
        max_bytes: 1_000_000,
        duration: 100,
        price_per_byte: 1,
        // 100 anchor blocks is well inside `RequestTimeout` and leaves time to
        // submit the terms.
        valid_until: anchor_block + 100,
        nonce,
        replica_params: None,
        bucket: storage_primitives::BucketTarget::New,
    };
    let signed_terms = sign_terms(&alice_keypair, terms);
    let bucket_id = admin
        .create_bucket_with_primary(
            alice_ss58.clone(),
            signed_terms,
            // Public: the shared harness backs suites written under the open
            // (pre-visibility) challenge semantics.
            storage_client::Visibility::Public,
        )
        .await
        .expect("create Alice's setup bucket");

    Some(ChainSetup {
        alice_ss58,
        bob_ss58,
        bucket_id,
    })
}

// ─── Per-client factories ─────────────────────────────────────────────────────

/// Build an `AdminClient` signed by Alice. Returns `None` if the chain is down.
pub async fn alice_admin() -> Option<AdminClient> {
    let mut client = AdminClient::new(chain_config(), Signer::from_seed("//Alice").ok()?).ok()?;
    if client.connect().await.is_err() {
        return None;
    }
    Some(client)
}

/// Build a `ChallengerClient` signed by Alice. Returns `None` if the chain is down.
pub async fn alice_challenger() -> Option<ChallengerClient> {
    let mut client =
        ChallengerClient::new(chain_config(), Signer::from_seed("//Alice").ok()?).ok()?;
    if client.connect().await.is_err() {
        return None;
    }
    Some(client)
}

/// Build a `ProviderClient` signed by the dev account at `seed`. Returns `None`
/// if the chain is down.
async fn dev_provider(seed: &str) -> Option<ProviderClient> {
    let mut client = ProviderClient::new(chain_config(), Signer::from_seed(seed).ok()?).ok()?;
    if client.connect().await.is_err() {
        return None;
    }
    Some(client)
}

/// Build a `ProviderClient` signed by Alice, the provider `chain_setup`
/// registers. Returns `None` if the chain is down.
pub async fn alice_provider() -> Option<ProviderClient> {
    dev_provider("//Alice").await
}

/// Build a `ProviderClient` signed by Bob, who is never registered as a
/// provider. Returns `None` if the chain is down.
pub async fn bob_provider() -> Option<ProviderClient> {
    dev_provider("//Bob").await
}

/// Build a read-only `DiscoveryClient`. Returns `None` if the chain is down.
pub async fn dev_discovery() -> Option<DiscoveryClient> {
    let mut client = DiscoveryClient::new(chain_config()).ok()?;
    if client.connect().await.is_err() {
        return None;
    }
    Some(client)
}

// ─── In-process provider node (for StorageUserClient tests) ──────────────────

/// Spawn an in-process provider node on a random port and return its URL.
///
/// Uses `//Alice` as the signing key and publishes a matching on-chain
/// registration, so endpoints that sign commitments (`/commit`, `/commitment`,
/// `/checkpoint-signature`, `/delete`) work end-to-end. `//Alice` is granted
/// `Admin` on every bucket.
pub async fn start_test_provider() -> String {
    start_provider(alice_admin_resolver()).await
}

/// Like [`start_test_provider`], but the provider has no agreement on any
/// bucket, so every bucket request answers 403 `no_agreement`.
pub async fn start_test_provider_without_agreement() -> String {
    start_provider(alice_admin_resolver().without_agreement()).await
}

/// Every bucket resolves as private, with `//Alice` as `Admin`.
fn alice_admin_resolver() -> StaticMembershipResolver {
    StaticMembershipResolver::private(vec![(dev_account("alice"), Role::Admin).into()])
}

async fn start_provider(resolver: StaticMembershipResolver) -> String {
    // The spawned server lives for the whole test binary, so its database
    // outlives any guard this could hand back: keep the directory. It is left
    // behind under the temp dir, named `provider_storage::TEMP_DIR_PREFIX*`.
    let (storage, dir) = temp_rocksdb();
    let _ = dir.keep();
    let deps = ProviderDeps {
        storage,
        auth: Arc::new(Authenticator::new(resolver)),
        version: "test",
        genesis_hash: Default::default(),
    };
    let state = ProviderState::with_seed(deps, "//Alice").expect("//Alice is a valid SURI");
    publish_matching_registration(&state);
    publish_anchor_block(&state);
    let app = create_router(Arc::new(state), None);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(provider_http::server::serve(
        listener,
        app,
        provider_http::server::ServeConfig::default(),
    ));

    tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
    format!("http://{addr}")
}

/// Publish a non-zero anchor block, as the chain-state coordinator does on its
/// first chain read. Before that the provider rejects writes with
/// `503 chain_state_not_ready`.
fn publish_anchor_block(state: &ProviderState) {
    state
        .chain_state()
        .current_anchor_block
        .store(1, Ordering::Relaxed);
}

/// Publish a registration snapshot whose `public_key` matches this state's own
/// signing key, as the chain-state coordinator would once the provider is
/// registered on chain. Signing endpoints refuse without one.
fn publish_matching_registration(state: &ProviderState) {
    let public_key = state
        .signer()
        .expect("test provider signs with //Alice")
        .public_key_bytes()
        .to_vec();
    state
        .chain_state()
        .provider_info
        .write()
        .replace(provider_types::ProviderInfo {
            multiaddr: "/ip4/127.0.0.1/tcp/3333".to_string(),
            public_key,
            stake: 1_000_000_000_000,
            committed_bytes: 0,
            settings: provider_types::ProviderSettings {
                min_duration: 10,
                max_duration: 100_000,
                price_per_byte: 1,
                accepting_primary: true,
                replica_sync_price: None,
                accepting_extensions: true,
                max_capacity: 0,
                min_agreement_bytes: 0,
            },
            stats: Default::default(),
        });
}

/// Spawn `n` independent in-process provider nodes.
pub async fn start_providers(n: usize) -> Vec<String> {
    let mut urls = Vec::with_capacity(n);
    for _ in 0..n {
        urls.push(start_test_provider().await);
    }
    urls
}

/// Buckets [`make_client`] sets the test provider's agreement for.
pub const TEST_BUCKETS: std::ops::RangeInclusive<u64> = 1..=8;

/// Build a `StorageUserClient` pointed at the given provider URL.
/// The chain WS URL is a placeholder — these integration tests never touch the chain.
///
/// Signs provider requests as `//Alice`, matching the `Admin` member granted by
/// [`start_test_provider`], so uploads/commits are authorized. Sets the
/// agreement of [`start_test_provider`] for every bucket in [`TEST_BUCKETS`].
pub fn make_client(provider_url: String) -> StorageUserClient {
    let client = StorageUserClient::new(
        ClientConfig {
            chain_ws_url: CHAIN_WS.to_string(),
            provider_urls: vec![provider_url],
            timeout_secs: 10,
            enable_retries: false,
        },
        subxt_signer::sr25519::dev::alice().into(),
    )
    .expect("ClientConfig should be valid");
    TEST_BUCKETS.fold(client, |client, bucket_id| {
        client.with_agreement(
            bucket_id,
            ProviderAgreement {
                agreement_id: Default::default(),
                genesis_hash: Default::default(),
                provider_public_key: subxt_signer::sr25519::dev::alice().public_key().0.to_vec(),
                provider: dev_account("alice"),
                chain: None,
            },
        )
    })
}
