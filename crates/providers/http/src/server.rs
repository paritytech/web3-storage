// SPDX-License-Identifier: Apache-2.0

//! Accept loop for the API router: `axum::serve` with connection limits and
//! timeouts, which `axum::serve` 0.7 does not offer.

use axum::{extract::ConnectInfo, Router};
use hyper_util::{
    rt::{TokioExecutor, TokioIo, TokioTimer},
    server::conn::auto::Builder,
    service::TowerToHyperService,
};
use std::{
    collections::HashMap,
    io,
    net::IpAddr,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::{net::TcpListener, sync::Semaphore};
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
    /// Time after which a connection is closed, also in the middle of a
    /// response. Frees the slot of a client that stops reading; clients
    /// reconnect.
    pub max_connection_lifetime: Duration,
    /// Reverse proxies. All their clients share the proxy's IP, so the proxy
    /// has to limit connections per client.
    pub trusted_proxies: Vec<IpAddr>,
}

impl Default for ServeConfig {
    fn default() -> Self {
        Self {
            max_connections: 512,
            max_connections_per_ip: 32,
            header_read_timeout: Duration::from_secs(30),
            max_connection_lifetime: Duration::from_secs(600),
            trusted_proxies: Vec::new(),
        }
    }
}

/// Open connections per client IP.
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
/// `ConnectInfo<SocketAddr>`.
pub async fn serve(listener: TcpListener, app: Router, config: ServeConfig) -> ! {
    let connections = Arc::new(Semaphore::new(config.max_connections));
    let peers = PeerCounts::default();
    // HTTP/1 only: the header-read timeout does not apply to HTTP/2.
    let mut builder = Builder::new(TokioExecutor::new()).http1_only();
    builder
        .http1()
        .timer(TokioTimer::new())
        .header_read_timeout(config.header_read_timeout);
    loop {
        if connections.available_permits() == 0 {
            tracing::warn!(
                "{} connections open, the limit; new clients wait",
                config.max_connections
            );
        }
        let permit = Arc::clone(&connections)
            .acquire_owned()
            .await
            .expect("the semaphore is never closed");
        let (stream, peer) = match listener.accept().await {
            Ok(connection) => connection,
            Err(error) if is_connection_error(&error) => continue,
            Err(error) => {
                // As `axum::serve`: likely out of file descriptors, so wait
                // for some to close.
                tracing::error!("accept error: {error}");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        let ip = peer.ip().to_canonical();
        let slot = if config.trusted_proxies.contains(&ip) {
            None
        } else {
            match PeerSlot::take(&peers, ip, config.max_connections_per_ip) {
                Some(slot) => Some(slot),
                // Over the limit: dropping the stream closes it.
                None => continue,
            }
        };
        let service = AddExtension::new(app.clone(), ConnectInfo(peer));
        let builder = builder.clone();
        let lifetime = config.max_connection_lifetime;
        tokio::spawn(async move {
            let _permit = permit;
            let _slot = slot;
            // An error means the client closed the connection or timed out.
            let _ = tokio::time::timeout(
                lifetime,
                builder.serve_connection(TokioIo::new(stream), TowerToHyperService::new(service)),
            )
            .await;
        });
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
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut third = TcpStream::connect(addr).await.unwrap();
        assert!(!closed_within_a_second(&mut third).await);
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
