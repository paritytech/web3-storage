// SPDX-License-Identifier: Apache-2.0

//! Accept loop for the API router: `axum::serve` with a connection cap and
//! header and body read timeouts, which `axum::serve` 0.7 does not offer.

use axum::{extract::ConnectInfo, Router};
use hyper_util::{
    rt::{TokioExecutor, TokioIo, TokioTimer},
    server::conn::auto::Builder,
    service::TowerToHyperService,
};
use std::{io, sync::Arc, time::Duration};
use tokio::{net::TcpListener, sync::Semaphore};
use tower_http::{add_extension::AddExtension, timeout::RequestBodyTimeout};

/// Connections served at once. Each holds a socket and a task.
const MAX_CONNECTIONS: usize = 512;

/// Time a client has to send the headers of each request on a connection.
/// Also closes an idle keep-alive connection.
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Time a client has to send a request body, which `DefaultBodyLimit` caps.
const BODY_READ_TIMEOUT: Duration = Duration::from_secs(60);

/// Serve `app` on `listener` until the task is dropped. Handlers can extract
/// `ConnectInfo<SocketAddr>`.
pub async fn serve(listener: TcpListener, app: Router) -> ! {
    let app = RequestBodyTimeout::new(app, BODY_READ_TIMEOUT);
    let connections = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    // HTTP/1 only: the header-read timeout does not apply to HTTP/2.
    let mut builder = Builder::new(TokioExecutor::new()).http1_only();
    builder
        .http1()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_READ_TIMEOUT);
    loop {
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
        let service = AddExtension::new(app.clone(), ConnectInfo(peer));
        let builder = builder.clone();
        tokio::spawn(async move {
            let _permit = permit;
            // An error means the client closed the connection or timed out.
            let _ = builder
                .serve_connection_with_upgrades(
                    TokioIo::new(stream),
                    TowerToHyperService::new(service),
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

    #[tokio::test]
    async fn handlers_see_the_peer_address() {
        let app = Router::new().route(
            "/peer",
            get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.ip().to_string() }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, app));

        let body = reqwest::get(format!("http://{addr}/peer"))
            .await
            .unwrap()
            .text()
            .await
            .unwrap();

        assert_eq!(body, "127.0.0.1");
    }
}
