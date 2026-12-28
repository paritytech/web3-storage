// SPDX-License-Identifier: Apache-2.0

//! Accept loop for the API router: `axum::serve` with connection limits and
//! timeouts, which `axum::serve` 0.7 does not offer.

use crate::HttpMetrics;
use axum::{extract::ConnectInfo, Extension, Router};
use hyper_util::{
    rt::{TokioExecutor, TokioIo, TokioTimer},
    server::conn::auto::Builder,
    service::TowerToHyperService,
};
use std::{
    collections::HashMap,
    convert::Infallible,
    io,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{OwnedSemaphorePermit, Semaphore},
};
use tower_http::add_extension::AddExtension;

/// Connection limits and timeouts of [`serve`].
#[derive(Clone, Debug)]
pub struct ServeConfig {
    /// Connections served at once. Each holds a socket and a task.
    pub max_connections: usize,
    /// Connections served at once for one client IP, so one client cannot
    /// take every slot. Not applied to `trusted_proxies`.
    pub max_connections_per_ip: usize,
    /// Time a client has to send the headers of each request on a
    /// connection. Also closes an idle keep-alive connection.
    pub header_read_timeout: Duration,
    /// Time after which a connection stops taking requests: it finishes the
    /// response in progress, then closes. A client that does not read that
    /// response within [`CLOSE_GRACE`] loses it. Frees the slot of a client
    /// that stops reading; clients reconnect.
    pub max_connection_lifetime: Duration,
    /// Reverse proxies. All their clients share the proxy's IP, so the proxy
    /// has to limit connections per client. On their requests the
    /// `/negotiate` rate limit keys on the client in `X-Forwarded-For`.
    pub trusted_proxies: Vec<IpAddr>,
    /// Counts the connections closed by `max_connections_per_ip`; `None`
    /// disables recording.
    pub metrics: Option<HttpMetrics>,
}

impl ServeConfig {
    /// Default for [`Self::max_connections`]. Each connection takes one file
    /// descriptor from the limit that the process shares with the store.
    pub const DEFAULT_MAX_CONNECTIONS: usize = 512;
}

impl Default for ServeConfig {
    fn default() -> Self {
        Self {
            max_connections: Self::DEFAULT_MAX_CONNECTIONS,
            max_connections_per_ip: 32,
            header_read_timeout: Duration::from_secs(30),
            max_connection_lifetime: Duration::from_secs(600),
            trusted_proxies: Vec::new(),
            metrics: None,
        }
    }
}

/// Time a connection past its lifetime has to finish its response.
pub const CLOSE_GRACE: Duration = Duration::from_secs(30);

/// The address one client is counted under: an IPv4 address, or the /64 of
/// an IPv6 address, because one IPv6 client usually holds a whole /64.
pub(crate) fn client_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(ip) => IpAddr::V6((u128::from(ip) & !u128::from(u64::MAX)).into()),
        ip => ip,
    }
}

/// The reverse proxies of [`ServeConfig::trusted_proxies`]. [`serve`] adds
/// them to every request as an extension.
#[derive(Clone)]
pub(crate) struct TrustedProxies(Arc<[IpAddr]>);

impl TrustedProxies {
    pub(crate) fn new(proxies: &[IpAddr]) -> Self {
        Self(proxies.iter().map(IpAddr::to_canonical).collect())
    }

    /// Whether `ip` is one of the proxies. An IPv4-mapped address matches
    /// its IPv4 address.
    pub(crate) fn contains(&self, ip: IpAddr) -> bool {
        self.0.contains(&ip.to_canonical())
    }
}

/// Open connections per client (see [`client_key`]).
type PeerCounts = Arc<Mutex<HashMap<IpAddr, usize>>>;

/// One open connection of `ip`; dropping it frees the slot.
struct PeerSlot {
    counts: PeerCounts,
    ip: IpAddr,
}

impl PeerSlot {
    /// A slot for `ip`, or `None` when `ip` already has `limit` connections.
    fn take(counts: &PeerCounts, ip: IpAddr, limit: usize) -> Option<Self> {
        let mut map = counts.lock().unwrap_or_else(PoisonError::into_inner);
        let count = map.entry(ip).or_default();
        if *count >= limit {
            return None;
        }
        *count += 1;
        Some(Self {
            counts: Arc::clone(counts),
            ip,
        })
    }
}

impl Drop for PeerSlot {
    fn drop(&mut self) {
        let mut map = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = map.get_mut(&self.ip) {
            *count -= 1;
            if *count == 0 {
                map.remove(&self.ip);
            }
        }
    }
}

/// Serve `app` on `listener` until the task is dropped. Handlers can extract
/// `ConnectInfo<SocketAddr>`, and the `/negotiate` rate limit reads
/// `config.trusted_proxies` from each request. Returns only if the connection
/// semaphore closes, which this function never does.
pub async fn serve(
    listener: TcpListener,
    app: Router,
    config: ServeConfig,
) -> io::Result<Infallible> {
    let connections = Arc::new(Semaphore::new(config.max_connections));
    let peers = PeerCounts::default();
    let trusted_proxies = TrustedProxies::new(&config.trusted_proxies);
    let app = app.layer(Extension(trusted_proxies.clone()));
    let mut warned_full = false;
    // HTTP/1 only: the header-read timeout does not apply to HTTP/2.
    let mut builder = Builder::new(TokioExecutor::new()).http1_only();
    builder
        .http1()
        .timer(TokioTimer::new())
        .header_read_timeout(config.header_read_timeout);

    loop {
        // 1. Warn once each time the global limit is reached.
        let full = connections.available_permits() == 0;
        if full && !warned_full {
            tracing::warn!(
                "{} connections open, the limit; new clients wait",
                config.max_connections
            );
        }
        warned_full = full;

        // 2. Wait for a global slot before `accept`: while every slot is in
        //    use, new clients wait in the kernel queue without a file descriptor.
        let permit = Arc::clone(&connections)
            .acquire_owned()
            .await
            .map_err(|error| {
                io::Error::other(format!("HTTP server cannot accept connections: {error}"))
            })?;

        // 3. Accept the connection. On an error, `continue` frees the slot.
        let Some((stream, peer)) = accept_connection(&listener).await else {
            continue;
        };

        // 4. Take a per-IP slot, or close the connection by dropping it. A
        //    trusted proxy has no per-IP limit and takes no slot.
        let slot = if trusted_proxies.contains(peer.ip()) {
            None
        } else {
            let Some(slot) =
                PeerSlot::take(&peers, client_key(peer.ip()), config.max_connections_per_ip)
            else {
                if let Some(metrics) = &config.metrics {
                    metrics.count_connection_over_client_limit();
                }
                continue;
            };
            Some(slot)
        };

        // 5. Serve the connection in its own task, which frees both slots when
        //    it ends.
        let service = AddExtension::new(app.clone(), ConnectInfo(peer));
        tokio::spawn(serve_connection(
            builder.clone(),
            stream,
            service,
            config.max_connection_lifetime,
            (permit, slot),
        ));
    }
}

/// Accept the next connection, or return `None` after an accept error.
async fn accept_connection(listener: &TcpListener) -> Option<(TcpStream, SocketAddr)> {
    match listener.accept().await {
        Ok(connection) => Some(connection),
        Err(error) if is_connection_error(&error) => None,
        Err(error) => {
            tracing::error!("accept error: {error}");
            tokio::time::sleep(Duration::from_secs(1)).await;
            None
        }
    }
}

/// Serve one connection for at most `lifetime` plus [`CLOSE_GRACE`].
/// Dropping `_slots` when this returns frees the connection's slots.
async fn serve_connection(
    builder: Builder<TokioExecutor>,
    stream: TcpStream,
    service: AddExtension<Router, ConnectInfo<SocketAddr>>,
    lifetime: Duration,
    _slots: (OwnedSemaphorePermit, Option<PeerSlot>),
) {
    let connection =
        builder.serve_connection(TokioIo::new(stream), TowerToHyperService::new(service));
    tokio::pin!(connection);
    // An error means the client closed the connection or timed out.
    if tokio::time::timeout(lifetime, connection.as_mut())
        .await
        .is_err()
    {
        connection.as_mut().graceful_shutdown();
        let _ = tokio::time::timeout(CLOSE_GRACE, connection).await;
    }
}

/// A failure of one client's connection, not of the listener.
fn is_connection_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use std::net::SocketAddr;
    use substrate_prometheus_endpoint::{prometheus::TextEncoder, Registry};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };

    /// Address of a server for `app` with `config`.
    async fn start(app: Router, config: ServeConfig) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, app, config));
        addr
    }

    /// Whether the server closes `stream` within one second.
    async fn closed_within_a_second(stream: &mut TcpStream) -> bool {
        let mut buf = [0u8; 1];
        matches!(
            tokio::time::timeout(Duration::from_secs(1), stream.read(&mut buf)).await,
            Ok(Ok(0) | Err(_))
        )
    }

    const REQUEST: &[u8] = b"GET / HTTP/1.1\r\nhost: localhost\r\n\r\n";

    /// Whether `stream` receives a 200 response within `wait`.
    async fn responds_within(stream: &mut TcpStream, wait: Duration) -> bool {
        let mut status_line = [0u8; 12];
        let read = tokio::time::timeout(wait, stream.read_exact(&mut status_line)).await;
        matches!(read, Ok(Ok(_))) && &status_line == b"HTTP/1.1 200"
    }

    /// The limit bounds the file descriptors the server takes from the
    /// process: a connection over it waits in the kernel queue, where it has
    /// no descriptor, until another connection closes.
    #[tokio::test]
    async fn a_connection_over_the_global_limit_waits_for_a_free_slot() {
        let config = ServeConfig {
            max_connections: 1,
            ..ServeConfig::default()
        };
        let app = Router::new().route("/", get(|| async {}));
        let addr = start(app, config).await;

        let mut first = TcpStream::connect(addr).await.unwrap();
        first.write_all(REQUEST).await.unwrap();
        assert!(responds_within(&mut first, Duration::from_secs(5)).await);

        let mut second = TcpStream::connect(addr).await.unwrap();
        second.write_all(REQUEST).await.unwrap();
        assert!(!responds_within(&mut second, Duration::from_millis(300)).await);

        drop(first);
        assert!(responds_within(&mut second, Duration::from_secs(5)).await);
    }

    #[tokio::test]
    async fn handlers_see_the_peer_address() {
        let app = Router::new().route(
            "/peer",
            get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.ip().to_string() }),
        );
        let addr = start(app, ServeConfig::default()).await;

        let body = reqwest::get(format!("http://{addr}/peer"))
            .await
            .unwrap()
            .text()
            .await
            .unwrap();

        assert_eq!(body, "127.0.0.1");
    }

    #[tokio::test]
    async fn half_sent_headers_time_out() {
        let config = ServeConfig {
            header_read_timeout: Duration::from_millis(100),
            ..ServeConfig::default()
        };
        let addr = start(Router::new(), config).await;

        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(b"GET / HT").await.unwrap();

        assert!(closed_within_a_second(&mut stream).await);
    }

    #[tokio::test]
    async fn a_connection_over_the_per_ip_limit_is_closed() {
        let config = ServeConfig {
            max_connections_per_ip: 1,
            ..ServeConfig::default()
        };
        let addr = start(Router::new(), config).await;

        let mut first = TcpStream::connect(addr).await.unwrap();
        let mut second = TcpStream::connect(addr).await.unwrap();

        assert!(closed_within_a_second(&mut second).await);
        assert!(!closed_within_a_second(&mut first).await);
        // The slot is free again once the first connection closes.
        drop(first);
        let mut accepted = false;
        for _ in 0..20 {
            let mut third = TcpStream::connect(addr).await.unwrap();
            if !closed_within_a_second(&mut third).await {
                accepted = true;
                break;
            }
        }
        assert!(accepted, "the slot was not freed");
    }

    /// The client gets no response and the node logs nothing, so this counter
    /// is the operator's only sign of a proxy missing from `trusted_proxies`
    /// or of many clients behind one address.
    #[tokio::test]
    async fn a_connection_over_the_per_ip_limit_is_counted() {
        let registry = Registry::new();
        let config = ServeConfig {
            max_connections_per_ip: 1,
            metrics: Some(HttpMetrics::register(&registry).unwrap()),
            ..ServeConfig::default()
        };
        let addr = start(Router::new(), config).await;

        let _first = TcpStream::connect(addr).await.unwrap();
        let mut second = TcpStream::connect(addr).await.unwrap();
        assert!(closed_within_a_second(&mut second).await);

        let scrape = TextEncoder::new()
            .encode_to_string(&registry.gather())
            .unwrap();
        assert!(
            scrape.contains("http_connections_over_client_limit_total 1\n"),
            "{scrape}"
        );
    }

    /// All clients of a proxy connect from the proxy's address.
    #[tokio::test]
    async fn a_trusted_proxy_has_no_per_ip_limit() {
        let config = ServeConfig {
            max_connections_per_ip: 1,
            trusted_proxies: vec!["127.0.0.1".parse().unwrap()],
            ..ServeConfig::default()
        };
        let addr = start(Router::new(), config).await;

        let mut first = TcpStream::connect(addr).await.unwrap();
        let mut second = TcpStream::connect(addr).await.unwrap();

        assert!(!closed_within_a_second(&mut first).await);
        assert!(!closed_within_a_second(&mut second).await);
    }

    #[tokio::test]
    async fn a_connection_closes_after_its_lifetime() {
        let config = ServeConfig {
            max_connection_lifetime: Duration::from_millis(100),
            ..ServeConfig::default()
        };
        let addr = start(Router::new(), config).await;

        let mut stream = TcpStream::connect(addr).await.unwrap();

        assert!(closed_within_a_second(&mut stream).await);
    }
}
