// SPDX-License-Identifier: GPL-3.0-only

//! CLI argument parsing for the storage provider node.

use crate::chain_connection::{ChainTransport, SpecSource};
use clap::Parser;
use provider_storage::StorageBackendSpec;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;

/// Storage backend to run.
///
/// `rename_all` keeps the values lower-case instead of clap's kebab-case
/// default, so an engine reads as `rocksdb` rather than `rocks-db`.
#[derive(Clone, Debug, clap::ValueEnum)]
#[value(rename_all = "lower")]
pub enum StorageBackendKind {
    /// Persistent RocksDB storage.
    RocksDb,
}

impl StorageBackendKind {
    /// The spec for this engine, rooted at `path`.
    ///
    /// The only place a kind becomes a spec, so a new engine is one arm here.
    pub fn spec(&self, path: PathBuf) -> StorageBackendSpec {
        match self {
            Self::RocksDb => StorageBackendSpec::RocksDb { path },
        }
    }
}

/// Storage Provider Node - Off-chain storage server for Web3 Storage.
#[derive(Debug, Parser)]
#[command(name = "storage-provider-node", version = crate::VERSION, about)]
pub struct Cli {
    #[clap(flatten)]
    pub storage: StorageParams,

    #[clap(flatten)]
    pub chain: ChainParams,

    #[clap(flatten)]
    pub rpc: RpcParams,

    #[clap(flatten)]
    pub read_limits: provider_http::ReadLimits,

    #[clap(flatten)]
    pub prometheus: PrometheusParams,

    #[clap(flatten)]
    pub key: KeyParams,

    #[clap(flatten)]
    pub replica_sync: ReplicaSyncParams,

    #[clap(flatten)]
    pub challenge_responder: ChallengeResponderParams,

    #[clap(flatten)]
    pub auth: AuthParams,

    #[clap(flatten)]
    pub agreement_claims: AgreementClaimParams,
}

/// Parameters for the storage backend.
#[derive(Debug, clap::Args)]
pub struct StorageParams {
    /// Storage backend to use.
    #[arg(long, value_enum, default_value_t = StorageBackendKind::RocksDb)]
    pub storage_backend: StorageBackendKind,

    /// Directory holding the chunks and the MMR state.
    #[arg(long, default_value = "./provider-data", env = "STORAGE_PATH")]
    pub storage_path: PathBuf,
}

impl StorageParams {
    /// The backend these flags describe.
    pub fn spec(&self) -> StorageBackendSpec {
        self.storage_backend.spec(self.storage_path.clone())
    }
}

/// Parameters for the HTTP server.
#[derive(Debug, clap::Args)]
pub struct RpcParams {
    /// Address to bind the HTTP server to.
    #[arg(
        long,
        value_name = "ADDR",
        default_value = "0.0.0.0:3333",
        env = "BIND_ADDR"
    )]
    pub bind_addr: String,

    /// Public multiaddr to advertise on chain instead of the bind-derived one.
    ///
    /// On hosted deployments the bind address (e.g. `0.0.0.0:3333`) is not
    /// reachable by clients, so the multiaddr sync would otherwise pin a
    /// useless `/ip4/127.0.0.1/tcp/3333` on chain. Set this to the
    /// externally-reachable address — typically a TLS-terminating reverse
    /// proxy — and the sync maintains it instead, e.g.
    /// `/dns4/example.com/tcp/443/tls/http/http-path/web3-storage-provider`.
    ///
    /// The value must convert to an HTTP(S) URL, because other providers and
    /// clients reach the node through that URL. An empty value is rejected.
    #[arg(
        long,
        value_name = "MULTIADDR",
        value_parser = parse_public_multiaddr,
        env = "PUBLIC_MULTIADDR"
    )]
    pub public_multiaddr: Option<String>,

    /// Comma-separated reverse-proxy IPs. On requests from these, the
    /// `/negotiate` rate limit keys on the last `X-Forwarded-For` entry that
    /// is not one of these IPs. Each proxy must append to or overwrite
    /// `X-Forwarded-For`. The per-IP connection limit does not apply to these
    /// IPs, so the proxy must limit connections per client. All clients of a
    /// proxy that is not in this list share the connection limit of one
    /// client; the `provider_http_connections_over_client_limit_total` metric
    /// counts the connections the node closes at that limit.
    #[arg(
        long,
        value_name = "IP",
        env = "TRUSTED_PROXIES",
        value_delimiter = ','
    )]
    pub trusted_proxies: Vec<std::net::IpAddr>,

    /// Most client connections the HTTP server serves at once. Further
    /// clients wait until a connection closes. Each connection takes one file
    /// descriptor: the node needs this count plus 640 descriptors for the
    /// RocksDB store and its other connections, and warns at start-up when
    /// the limit on open file descriptors is lower.
    #[arg(
        long,
        value_name = "COUNT",
        env = "HTTP_MAX_CONNECTIONS",
        default_value_t = provider_http::server::ServeConfig::DEFAULT_MAX_CONNECTIONS as u32,
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    pub http_max_connections: u32,

    /// Comma-separated list of browser origins allowed via CORS
    /// (e.g. "https://app.example.com,http://localhost:5174").
    /// A `*` entry allows any origin. When unset, all origins are allowed
    /// (permissive) - set this in production.
    #[arg(
        long,
        value_name = "ORIGIN",
        env = "CORS_ALLOWED_ORIGINS",
        value_delimiter = ','
    )]
    pub cors_allowed_origins: Option<Vec<String>>,
}

/// Parameters for the chain connection.
#[derive(Debug, clap::Args)]
pub struct ChainParams {
    /// WebSocket URL for the parachain RPC.
    #[arg(
        long,
        value_name = "URL",
        default_value = "ws://127.0.0.1:2222",
        env = "CHAIN_RPC"
    )]
    pub chain_rpc: String,

    /// How to talk to the chain: an external RPC node or the embedded smoldot
    /// light client (which needs no operated RPC infrastructure).
    #[arg(
        long,
        value_enum,
        value_name = "TRANSPORT",
        default_value_t = TransportKind::Rpc,
        env = "CHAIN_TRANSPORT"
    )]
    pub chain_transport: TransportKind,

    /// Time limit, in seconds, for connecting to the chain. If the limit
    /// passes at startup, the node exits; on a reconnect, the node retries.
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = 300,
        value_parser = clap::value_parser!(u64).range(1..),
        env = "CHAIN_CONNECT_TIMEOUT"
    )]
    pub chain_connect_timeout: u64,

    /// Relay-chain spec for the light transport: a spec file path (a raw
    /// spec with reachable boot nodes — the trust-preserving option), or a
    /// ws:// / wss:// node URL to fetch it from at startup (dev convenience;
    /// trusts that node).
    #[arg(long, value_name = "FILE|WS_URL", env = "RELAY_CHAIN_SPEC")]
    pub relay_chain_spec: Option<String>,

    /// Parachain spec for the light transport: a spec file path (a raw spec
    /// with boot nodes serving the light request-response protocols), or a
    /// ws:// / wss:// node URL to fetch it from. Required when
    /// --relay-chain-spec is a file; otherwise defaults to fetching from
    /// --chain-rpc.
    #[arg(long, value_name = "FILE|WS_URL", env = "PARA_CHAIN_SPEC")]
    pub para_chain_spec: Option<String>,
}

/// Parameters for the Prometheus `/metrics` exporter, named as on a Polkadot
/// SDK node. The exporter has its own listener, never the API router; if its
/// port cannot be bound, only metrics are lost.
#[derive(Debug, clap::Args)]
pub struct PrometheusParams {
    /// Port of the Prometheus exporter. The default avoids a collator's 9615.
    #[arg(
        long,
        value_name = "PORT",
        default_value_t = 9620,
        env = "PROMETHEUS_PORT"
    )]
    pub prometheus_port: u16,

    /// Serve the Prometheus exporter on all interfaces. By default it listens
    /// on localhost only.
    #[arg(long, env = "PROMETHEUS_EXTERNAL")]
    pub prometheus_external: bool,

    /// Do not serve the Prometheus exporter.
    #[arg(long, env = "NO_PROMETHEUS")]
    pub no_prometheus: bool,
}

impl PrometheusParams {
    /// Address the exporter listens on, or `None` when it is disabled.
    pub fn listen_addr(&self) -> Option<SocketAddr> {
        if self.no_prometheus {
            return None;
        }
        let ip = if self.prometheus_external {
            Ipv4Addr::UNSPECIFIED
        } else {
            Ipv4Addr::LOCALHOST
        };
        Some(SocketAddr::from((ip, self.prometheus_port)))
    }
}

/// Chain transport selection for `--chain-transport`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum TransportKind {
    /// External RPC node over WebSocket (`--chain-rpc`).
    Rpc,
    /// Embedded smoldot light client. Chain specs come from
    /// `--relay-chain-spec` / `--para-chain-spec` — a spec file path, or a
    /// ws:// URL to fetch from (dev only).
    Light,
}

/// Accept a `--public-multiaddr` that converts to an HTTP(S) URL.
fn parse_public_multiaddr(value: &str) -> Result<String, String> {
    storage_primitives::multiaddr::multiaddr_to_http_url(value.as_bytes())
        .map(|_| value.to_string())
        .map_err(|error| error.to_string())
}

/// A spec argument is a node URL to fetch from when it looks like a
/// WebSocket URL, and a spec file path otherwise.
fn spec_source(value: &str) -> SpecSource {
    if value.starts_with("ws://") || value.starts_with("wss://") {
        SpecSource::FetchFromRpc(value.to_string())
    } else {
        SpecSource::File(PathBuf::from(value))
    }
}

impl ChainParams {
    /// Resolve the CLI flags into a concrete [`ChainTransport`].
    ///
    /// Errors when the light transport has no relay spec source, or has a
    /// relay spec file but no `--para-chain-spec`.
    pub fn chain_transport(&self) -> Result<ChainTransport, String> {
        match self.chain_transport {
            TransportKind::Rpc => Ok(ChainTransport::Rpc {
                url: self.chain_rpc.clone(),
            }),
            TransportKind::Light => {
                let relay_spec = self.relay_chain_spec.as_deref().map(spec_source).ok_or(
                    "--chain-transport light needs --relay-chain-spec (a spec file, or, \
                     for dev, a ws:// node URL to fetch it from)"
                        .to_string(),
                )?;
                // Fetching from --chain-rpc trusts that node, so it is the
                // default only when the relay spec is fetched as well.
                let para_spec = match (self.para_chain_spec.as_deref(), &relay_spec) {
                    (Some(value), _) => spec_source(value),
                    (None, SpecSource::FetchFromRpc(_)) => {
                        SpecSource::FetchFromRpc(self.chain_rpc.clone())
                    }
                    (None, SpecSource::File(_)) => {
                        return Err(
                            "a --relay-chain-spec file needs --para-chain-spec too".to_string()
                        )
                    }
                };
                Ok(ChainTransport::LightClient {
                    relay_spec,
                    para_spec,
                })
            }
        }
    }
}

/// Parameters for provider identity and signing keys.
#[derive(Debug, clap::Args)]
pub struct KeyParams {
    /// Path to the keyfile: the JSON file `storage-cli provider
    /// generate-key` writes, or a plain secret seed phrase or derivation
    /// path (e.g., "//Alice"). The file must not be group- or world-readable
    /// (permissions <= 0600 on Unix). Required: the node signs commitments
    /// and challenge responses with this key.
    #[arg(long, value_name = "FILE")]
    pub keyfile: PathBuf,

    /// Signature scheme for the signing keypair derived from --keyfile — must
    /// match the scheme of the `public_key` registered on-chain. Defaults to
    /// the `keyScheme` of a JSON keyfile, else sr25519. A value that differs
    /// from the keyfile's `keyScheme` is an error. The extrinsic-submission
    /// account stays sr25519 regardless.
    #[arg(long, value_enum)]
    pub key_scheme: Option<provider_types::KeyScheme>,
}

impl KeyParams {
    /// Read the signing seed and scheme from `--keyfile`, with permission
    /// checks.
    pub fn load(&self) -> Result<provider_types::Keyfile, String> {
        provider_types::read_keyfile(&self.keyfile, self.key_scheme)
            .map_err(|error| error.to_string())
    }
}

/// Parameters for authentication and authorization.
#[derive(Debug, clap::Args)]
pub struct AuthParams {
    /// Cache TTL in seconds for membership lookups from the chain.
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = 30,
        env = "AUTH_CACHE_TTL"
    )]
    pub auth_cache_ttl: u64,

    /// Maximum allowed clock skew in seconds for request timestamps.
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = 300,
        value_parser = clap::value_parser!(u64).range(1..=86_400),
        env = "AUTH_MAX_SKEW"
    )]
    pub auth_max_skew: u64,

    /// Maximum age of cached membership served while the chain is unreachable.
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = 300,
        env = "AUTH_MAX_STALE"
    )]
    pub auth_max_stale: u64,

    /// Maximum number of buckets' membership resident in the cache at once.
    #[arg(
        long,
        value_name = "ENTRIES",
        default_value_t = 10_000,
        env = "AUTH_CACHE_MAX_ENTRIES"
    )]
    pub auth_cache_max_entries: u64,
}

/// Parameters for the challenge responder. It always runs: an unanswered
/// challenge slashes the provider's stake.
#[derive(Debug, clap::Args)]
pub struct ChallengeResponderParams {
    /// Seconds between periodic `Challenges` reconciliation scans.
    /// Challenges are normally handled event-driven from the finalized-block
    /// stream; this scan only catches events lost to edge cases.
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = 300,
        value_parser = clap::value_parser!(u64).range(1..=86_400),
        env = "CHALLENGE_POLL_INTERVAL"
    )]
    pub challenge_poll_interval: u64,

    /// Seconds one challenge read from the chain may take before it counts
    /// as failed and is retried.
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = provider_challenge::DEFAULT_READ_TIMEOUT.as_secs(),
        value_parser = clap::value_parser!(u64).range(1..=86_400),
        env = "CHALLENGE_READ_TIMEOUT"
    )]
    pub challenge_read_timeout: u64,

    /// Seconds a full `Challenges` scan may take before it counts as failed
    /// and is retried.
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = provider_challenge::DEFAULT_SCAN_TIMEOUT.as_secs(),
        value_parser = clap::value_parser!(u64).range(1..=86_400),
        env = "CHALLENGE_SCAN_TIMEOUT"
    )]
    pub challenge_scan_timeout: u64,

    /// Seconds one attempt waits for a proof from local storage. The proof
    /// task continues after that, and the next attempt waits for the same
    /// task and submits its result.
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = provider_challenge::DEFAULT_PROOF_TIMEOUT.as_secs(),
        value_parser = clap::value_parser!(u64).range(1..=86_400),
        env = "CHALLENGE_PROOF_TIMEOUT"
    )]
    pub challenge_proof_timeout: u64,

    /// Seconds before a scan retries a challenge whose read, proof gathering
    /// or submission failed or timed out.
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = provider_challenge::DEFAULT_RETRY_INTERVAL.as_secs(),
        value_parser = clap::value_parser!(u64).range(1..=86_400),
        env = "CHALLENGE_RETRY_INTERVAL"
    )]
    pub challenge_retry_interval: u64,
}

/// Parameters for the job that claims expired agreements.
#[derive(Debug, clap::Args)]
pub struct AgreementClaimParams {
    /// Seconds between passes that call `claim_expired_agreement` for this
    /// provider's agreements past the settlement window. A claim pays the
    /// provider and releases its committed capacity, and has no deadline.
    /// Each claim transaction spends fees from the provider account.
    /// A pass ends at the first claim that the node cannot submit or that is
    /// not finalized in time; the next pass claims the remaining agreements.
    /// The first pass runs at node start. 0 disables the job.
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = 43_200,
        env = "CLAIM_INTERVAL"
    )]
    claim_interval: u64,
}

impl AgreementClaimParams {
    /// The time between two passes, or `None` when the job is disabled
    /// (`--claim-interval 0`).
    pub fn interval(&self) -> Option<std::time::Duration> {
        (self.claim_interval > 0).then(|| std::time::Duration::from_secs(self.claim_interval))
    }
}

/// Parameters for replica synchronization.
#[derive(Debug, clap::Args)]
pub struct ReplicaSyncParams {
    /// Enable autonomous replica sync.
    #[arg(long, env = "ENABLE_REPLICA_SYNC")]
    pub enable_replica_sync: bool,

    /// Seconds between periodic replica duty reconciliation passes.
    /// Duties are normally discovered event-driven from the finalized-block
    /// stream; this pass only catches events lost to edge cases.
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = 600,
        value_parser = clap::value_parser!(u64).range(1..=86_400),
        env = "REPLICA_POLL_INTERVAL"
    )]
    pub replica_poll_interval: u64,
}

/// Descriptors for the chain connection, replica fetches, the metrics
/// endpoint and the standard streams.
const FD_RESERVE: u64 = 128;

impl Cli {
    /// File descriptors the node needs: the HTTP connections
    /// (`--http-max-connections`), the files of the selected storage backend
    /// and [`FD_RESERVE`].
    pub(crate) fn needed_fds(&self) -> u64 {
        u64::from(self.rpc.http_max_connections) + self.storage.spec().max_open_files() + FD_RESERVE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sp_core::crypto::ExposeSecret;

    const KEYFILE: &str = "/tmp/test-key";

    /// Parse `args` for a node started with the required `--keyfile`.
    fn parse<'a>(args: impl IntoIterator<Item = &'a str>) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(
            ["storage-provider-node", "--keyfile", KEYFILE]
                .into_iter()
                .chain(args),
        )
    }

    /// A node without a signing key cannot sign a commitment or answer a
    /// challenge, so it must not start.
    #[test]
    fn keyfile_is_required() {
        let error = Cli::try_parse_from(["storage-provider-node"]).unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        assert!(error.to_string().contains("--keyfile"), "{error}");
    }

    /// The help of `--http-max-connections` states "this count plus 640
    /// descriptors for the RocksDB store". Update that text when this test
    /// fails.
    #[test]
    fn needed_fds_is_the_connection_count_plus_640_with_rocksdb() {
        let needed_fds = |args: &[&str]| parse(args.iter().copied()).unwrap().needed_fds();
        assert_eq!(needed_fds(&[]), 512 + 640);
        assert_eq!(needed_fds(&["--http-max-connections", "1"]), 1 + 640);
        assert_eq!(
            needed_fds(&[
                "--storage-backend",
                "rocksdb",
                "--http-max-connections",
                "2000"
            ]),
            2000 + 640
        );
    }

    /// With no connection slot the server would accept no client.
    #[test]
    fn http_max_connections_parses_a_count_and_rejects_zero() {
        let with_connections = |count| parse(["--http-max-connections", count]);
        assert!(with_connections("0").is_err());
        assert_eq!(
            with_connections("2000").unwrap().rpc.http_max_connections,
            2000
        );
    }

    /// Other providers skip a provider whose multiaddr does not convert, so
    /// the node must not register one.
    #[test]
    fn public_multiaddr_must_convert_to_a_url() {
        let parse = |multiaddr| parse(["--public-multiaddr", multiaddr]);
        let hosted = "/dns4/example.com/tcp/443/tls/http/http-path/web3-storage-provider";
        assert_eq!(
            parse(hosted).unwrap().rpc.public_multiaddr.as_deref(),
            Some(hosted)
        );
        for multiaddr in [
            "",
            "example.com:443",
            "/dns4/example.com/udp/443",
            "/ip4/example.com/tcp/80",
        ] {
            assert_eq!(
                parse(multiaddr).unwrap_err().kind(),
                clap::error::ErrorKind::ValueValidation,
                "{multiaddr}"
            );
        }
    }

    #[test]
    fn default_values() {
        let cli = parse([]).unwrap();
        // Persistence is the default: an operator who passes no storage flags
        // must not silently get a backend that drops everything on restart.
        assert!(matches!(
            cli.storage.storage_backend,
            StorageBackendKind::RocksDb
        ));
        assert_eq!(cli.storage.storage_path, PathBuf::from("./provider-data"));
        assert_eq!(cli.rpc.bind_addr, "0.0.0.0:3333");
        assert_eq!(cli.chain.chain_rpc, "ws://127.0.0.1:2222");
        assert_eq!(cli.chain.chain_connect_timeout, 300);
        assert_eq!(
            cli.rpc.http_max_connections as usize,
            provider_http::server::ServeConfig::DEFAULT_MAX_CONNECTIONS
        );
        assert_eq!(
            cli.prometheus.listen_addr(),
            Some(SocketAddr::from(([127, 0, 0, 1], 9620)))
        );
        assert_eq!(cli.key.keyfile, PathBuf::from(KEYFILE));
        assert!(!cli.replica_sync.enable_replica_sync);
        assert_eq!(cli.replica_sync.replica_poll_interval, 600);
        assert_eq!(cli.challenge_responder.challenge_poll_interval, 300);
        assert_eq!(cli.challenge_responder.challenge_read_timeout, 30);
        assert_eq!(cli.challenge_responder.challenge_scan_timeout, 300);
        assert_eq!(cli.challenge_responder.challenge_proof_timeout, 30);
        assert_eq!(cli.challenge_responder.challenge_retry_interval, 60);
        assert_eq!(
            cli.agreement_claims.interval(),
            Some(std::time::Duration::from_secs(12 * 60 * 60))
        );
        assert_eq!(cli.read_limits, provider_http::ReadLimits::default());
    }

    /// Every build between two releases has the same crate version, so an
    /// operator can only identify a binary if the version also contains the
    /// commit.
    #[test]
    fn version_contains_the_crate_version_and_the_commit() {
        use clap::CommandFactory;
        let rendered = Cli::command().render_version();
        let commit = rendered
            .trim()
            .strip_prefix(concat!(
                "storage-provider-node ",
                env!("CARGO_PKG_VERSION"),
                "-"
            ))
            .unwrap_or_else(|| panic!("no crate version followed by a commit in '{rendered}'"));
        assert!(!commit.is_empty(), "empty commit in '{rendered}'");
    }

    #[test]
    fn read_limits_parse_and_reject_zero() {
        let cli = parse(["--read-max-bytes", "1048576", "--read-max-chunks", "64"]).unwrap();
        assert_eq!(
            cli.read_limits,
            provider_http::ReadLimits {
                max_bytes: 1 << 20,
                max_chunks: 64,
            }
        );
        for flag in ["--read-max-bytes", "--read-max-chunks"] {
            assert!(parse([flag, "0"]).is_err());
        }
    }

    #[test]
    fn challenge_timeouts_parse_and_reject_zero_and_more_than_a_day() {
        let flags = [
            "--challenge-read-timeout",
            "--challenge-scan-timeout",
            "--challenge-proof-timeout",
            "--challenge-retry-interval",
        ];
        let cli = parse(flags.iter().flat_map(|flag| [*flag, "7"])).unwrap();
        let params = &cli.challenge_responder;
        assert_eq!(
            [
                params.challenge_read_timeout,
                params.challenge_scan_timeout,
                params.challenge_proof_timeout,
                params.challenge_retry_interval,
            ],
            [7; 4]
        );
        for flag in flags {
            assert!(parse([flag, "0"]).is_err(), "{flag} 0 must be rejected");
            assert!(
                parse([flag, "86401"]).is_err(),
                "{flag} above one day must be rejected"
            );
        }
    }

    #[test]
    fn chain_connect_timeout_parses_and_rejects_zero() {
        let cli = parse(["--chain-connect-timeout", "900"]).unwrap();
        assert_eq!(cli.chain.chain_connect_timeout, 900);
        assert!(parse(["--chain-connect-timeout", "0"]).is_err());
    }

    /// The periodic challenge scan and replica pass find what a missed event
    /// left out, and an unanswered challenge slashes the provider. No value
    /// may turn them off or delay them by more than a day.
    #[test]
    fn poll_intervals_parse_and_reject_zero_and_more_than_a_day() {
        let flags = ["--challenge-poll-interval", "--replica-poll-interval"];
        let cli = parse(flags.iter().flat_map(|flag| [*flag, "7"])).unwrap();
        assert_eq!(cli.challenge_responder.challenge_poll_interval, 7);
        assert_eq!(cli.replica_sync.replica_poll_interval, 7);
        for flag in flags {
            assert!(parse([flag, "1"]).is_ok(), "{flag} 1 must parse");
            assert!(parse([flag, "86400"]).is_ok(), "{flag} one day must parse");
            assert!(parse([flag, "0"]).is_err(), "{flag} 0 must be rejected");
            assert!(
                parse([flag, "86401"]).is_err(),
                "{flag} above one day must be rejected"
            );
        }
    }

    /// The node rejects a request whose timestamp is too far from its clock,
    /// so that a captured signed header expires. A skew of 0 rejects a
    /// request whose timestamp differs from the clock by one second, and a
    /// very large skew accepts every timestamp.
    #[test]
    fn auth_max_skew_parses_and_rejects_zero_and_more_than_a_day() {
        let cli = parse(["--auth-max-skew", "86400"]).unwrap();
        assert_eq!(cli.auth.auth_max_skew, 86_400);
        assert!(parse(["--auth-max-skew", "1"]).is_ok());
        assert!(parse(["--auth-max-skew", "0"]).is_err());
        assert!(parse(["--auth-max-skew", "86401"]).is_err());
    }

    #[test]
    fn no_prometheus_disables_the_exporter() {
        let cli = parse(["--no-prometheus", "--prometheus-external"]).unwrap();
        assert_eq!(cli.prometheus.listen_addr(), None);
    }

    #[test]
    fn all_args_parse() {
        let cli = Cli::try_parse_from([
            "storage-provider-node",
            "--storage-backend",
            "rocksdb",
            "--storage-path",
            "/data",
            "--bind-addr",
            "127.0.0.1:4444",
            "--chain-rpc",
            "ws://example.com:9944",
            "--prometheus-port",
            "9621",
            "--prometheus-external",
            "--keyfile",
            "/tmp/test-key",
            "--enable-replica-sync",
            "--replica-poll-interval",
            "30",
            "--claim-interval",
            "0",
        ])
        .unwrap();

        assert!(matches!(
            cli.storage.storage_backend,
            StorageBackendKind::RocksDb
        ));
        assert_eq!(cli.storage.storage_path, PathBuf::from("/data"));
        assert_eq!(cli.rpc.bind_addr, "127.0.0.1:4444");
        assert_eq!(cli.chain.chain_rpc, "ws://example.com:9944");
        assert_eq!(
            cli.prometheus.listen_addr(),
            Some(SocketAddr::from(([0, 0, 0, 0], 9621)))
        );
        assert_eq!(cli.key.keyfile, PathBuf::from("/tmp/test-key"));
        assert!(cli.replica_sync.enable_replica_sync);
        assert_eq!(cli.replica_sync.replica_poll_interval, 30);
        assert_eq!(cli.agreement_claims.interval(), None);
    }

    /// Values are the engine names, and each maps to the matching spec.
    #[test]
    fn backend_value_is_the_engine_name() {
        let spec = |value: &str| parse(["--storage-backend", value]).map(|cli| cli.storage.spec());

        assert_eq!(
            spec("rocksdb").unwrap(),
            StorageBackendSpec::RocksDb {
                path: "./provider-data".into()
            }
        );

        for rejected in ["disk", "rocks-db", "inmemory"] {
            assert!(
                spec(rejected).is_err(),
                "--storage-backend {rejected} should be rejected"
            );
        }
    }

    #[test]
    fn transport_defaults_to_rpc() {
        let cli = parse([]).unwrap();
        assert!(matches!(cli.chain.chain_transport, TransportKind::Rpc));
        let transport = cli.chain.chain_transport().unwrap();
        assert!(matches!(transport, ChainTransport::Rpc { url } if url == "ws://127.0.0.1:2222"));
    }

    #[test]
    fn light_transport_resolves_spec_sources() {
        // Spec files win over RPC fetching.
        let cli = parse([
            "--chain-transport",
            "light",
            "--relay-chain-spec",
            "/specs/relay.json",
            "--para-chain-spec",
            "/specs/para.json",
        ])
        .unwrap();
        let ChainTransport::LightClient {
            relay_spec,
            para_spec,
        } = cli.chain.chain_transport().unwrap()
        else {
            panic!("expected light transport");
        };
        assert!(
            matches!(relay_spec, SpecSource::File(p) if p == PathBuf::from("/specs/relay.json").as_path())
        );
        assert!(
            matches!(para_spec, SpecSource::File(p) if p == PathBuf::from("/specs/para.json").as_path())
        );

        // A ws:// spec argument means "fetch from this node"; without a para
        // spec at all, the para spec fetches from --chain-rpc.
        let cli = parse([
            "--chain-transport",
            "light",
            "--relay-chain-spec",
            "ws://127.0.0.1:9900",
        ])
        .unwrap();
        let ChainTransport::LightClient {
            relay_spec,
            para_spec,
        } = cli.chain.chain_transport().unwrap()
        else {
            panic!("expected light transport");
        };
        assert!(
            matches!(relay_spec, SpecSource::FetchFromRpc(url) if url == "ws://127.0.0.1:9900")
        );
        assert!(matches!(para_spec, SpecSource::FetchFromRpc(url) if url == "ws://127.0.0.1:2222"));
    }

    #[test]
    fn light_transport_with_relay_spec_file_requires_para_spec() {
        let cli = parse([
            "--chain-transport",
            "light",
            "--relay-chain-spec",
            "/specs/relay.json",
        ])
        .unwrap();
        let err = cli.chain.chain_transport().unwrap_err();
        assert!(err.contains("--para-chain-spec"), "unexpected error: {err}");
    }

    #[test]
    fn light_transport_without_relay_source_errors() {
        let cli = parse(["--chain-transport", "light"]).unwrap();
        let err = cli.chain.chain_transport().unwrap_err();
        assert!(
            err.contains("--relay-chain-spec"),
            "unexpected error: {err}"
        );
    }

    fn key_params(keyfile: PathBuf) -> KeyParams {
        KeyParams {
            keyfile,
            key_scheme: None,
        }
    }

    /// The node must sign with the scheme of the key registered on chain.
    /// `storage-cli provider register` reads that scheme from the keyfile, so
    /// the node reads it from the same keyfile and stops at startup when
    /// `--key-scheme` differs from it.
    #[test]
    fn key_scheme_is_the_keyfile_value_else_the_flag() {
        use provider_types::KeyScheme;

        let path = std::env::temp_dir().join("cli-test-key-scheme-keyfile");
        let write_keyfile = |contents: &str| {
            std::fs::write(&path, contents).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            }
        };
        let load = |flags: &[&str]| {
            let keyfile = ["storage-provider-node", "--keyfile", path.to_str().unwrap()];
            Cli::try_parse_from([&keyfile, flags].concat())
                .unwrap()
                .key
                .load()
                .map(|keyfile| keyfile.key_scheme)
        };

        write_keyfile(r#"{"secretPhrase": "//Dave", "keyScheme": "ecdsa"}"#);
        assert_eq!(load(&[]).unwrap(), KeyScheme::Ecdsa);
        let err = load(&["--key-scheme", "eth"]).unwrap_err();
        assert!(
            err.contains("differs from --key-scheme"),
            "unexpected error: {err}"
        );

        write_keyfile("//Dave");
        assert_eq!(load(&[]).unwrap(), KeyScheme::Sr25519);
        assert_eq!(load(&["--key-scheme", "eth"]).unwrap(), KeyScheme::Eth);
    }

    #[test]
    fn load_seed_missing_file() {
        let params = key_params(PathBuf::from("/nonexistent/path/to/keyfile"));
        let err = params.load().unwrap_err();
        assert!(
            err.contains("cannot read keyfile"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn load_seed_empty_file() {
        let path = std::env::temp_dir().join("cli-test-empty-keyfile");
        std::fs::write(&path, "  \n").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        let err = key_params(path).load().unwrap_err();
        assert!(err.contains("empty"), "unexpected error: {err}");
    }

    /// A key file in another encoding, for example UTF-16, must produce the
    /// read error and not the "empty" error.
    #[test]
    fn load_seed_rejects_a_file_that_is_not_utf8() {
        let path = std::env::temp_dir().join("cli-test-not-utf8-keyfile");
        std::fs::write(&path, [0xff, 0xfe, b'/', 0, b'/', 0]).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        let err = key_params(path).load().unwrap_err();
        assert!(
            err.contains("cannot read keyfile"),
            "unexpected error: {err}"
        );
    }

    /// An editor adds a newline at the end of the file. A mnemonic with that
    /// newline derives no key, and a derivation path with it derives a
    /// different key.
    #[test]
    fn load_seed_removes_the_whitespace_around_the_seed() {
        let path = std::env::temp_dir().join("cli-test-keyfile");
        std::fs::write(&path, " \t//Charlie\n").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        let key = key_params(path).load().unwrap();
        assert_eq!(key.seed.expose_secret(), "//Charlie");
    }

    /// The node reads the JSON keyfile `storage-cli provider generate-key`
    /// writes, so an operator passes the same file to both programs.
    #[test]
    fn load_seed_from_json_keyfile() {
        let path = std::env::temp_dir().join("cli-test-json-keyfile");
        std::fs::write(
            &path,
            r#"{"secretPhrase": "//Dave", "ss58Address": "5abc"}"#,
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        let key = key_params(path.clone()).load().unwrap();
        assert_eq!(key.seed.expose_secret(), "//Dave");

        std::fs::write(&path, r#"{"secretPhrase": "  "}"#).unwrap();
        let err = key_params(path.clone()).load().unwrap_err();
        assert!(
            err.contains("empty secretPhrase"),
            "unexpected error: {err}"
        );

        std::fs::write(&path, r#"{"ss58Address": "5abc"}"#).unwrap();
        let err = key_params(path).load().unwrap_err();
        assert!(
            err.contains("invalid JSON keyfile"),
            "unexpected error: {err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn load_seed_rejects_world_readable() {
        use std::os::unix::fs::PermissionsExt;

        let path = std::env::temp_dir().join("cli-test-insecure-keyfile");
        std::fs::write(&path, "//Alice").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        let err = key_params(path).load().unwrap_err();
        assert!(
            err.contains("insecure permissions"),
            "unexpected error: {err}"
        );
    }
}
