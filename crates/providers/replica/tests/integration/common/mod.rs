// SPDX-License-Identifier: Apache-2.0

//! Shared harness for the crate's integration tests: a storage fixture and a
//! mock primary provider.

#![expect(clippy::unwrap_used, reason = "test code")]

use axum::extract::Query;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use base64::Engine;
use sp_core::H256;
use std::collections::HashMap;
use std::sync::Arc;

/// One canned answer from the mock primary: a status and a body. Tests serve
/// bodies a real primary could not produce, so this is a raw string rather
/// than a typed response.
pub(crate) type Reply = (StatusCode, String);

/// A non-success answer with an empty body.
pub(crate) fn status(status: StatusCode) -> Reply {
    (status, String::new())
}

/// A 200 answer with this body, valid JSON or not.
pub(crate) fn body(body: impl Into<String>) -> Reply {
    (StatusCode::OK, body.into())
}

/// `0x`-prefixed hex, the form both provider endpoints use for hashes.
pub(crate) fn hex_hash(hash: H256) -> String {
    format!("{hash:#x}")
}

pub(crate) fn base64(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

/// A `/mmr_peaks` body naming `mmr_root` and `peaks` verbatim.
pub(crate) fn peaks_body(mmr_root: &str, peaks: &[String]) -> Reply {
    body(serde_json::json!({ "bucket_id": 1, "mmr_root": mmr_root, "peaks": peaks }).to_string())
}

/// A `/node` body carrying `data` and `children` verbatim. A `None` field is
/// left out, as a real provider leaves it out.
pub(crate) fn node_body(hash: &str, data: Option<&str>, children: Option<Vec<String>>) -> Reply {
    let mut node = serde_json::json!({ "hash": hash });
    if let Some(data) = data {
        node["data"] = data.into();
    }
    if let Some(children) = children {
        node["children"] = children.into();
    }
    body(node.to_string())
}

/// A `/node` body for a chunk.
pub(crate) fn chunk_body(hash: H256, data: &[u8]) -> Reply {
    node_body(&hex_hash(hash), Some(&base64(data)), None)
}

/// A `/node` body for an internal node.
pub(crate) fn internal_body(hash: H256, left: H256, right: H256) -> Reply {
    node_body(
        &hex_hash(hash),
        None,
        Some(vec![hex_hash(left), hex_hash(right)]),
    )
}

#[derive(serde::Deserialize)]
struct NodeQuery {
    #[serde(rename = "bucket_id")]
    _bucket_id: u64,
    hash: String,
}

fn render(reply: &Reply) -> Response {
    (
        reply.0,
        [(header::CONTENT_TYPE, "application/json")],
        reply.1.clone(),
    )
        .into_response()
}

/// Mock primary serving only `/mmr_peaks`.
pub(crate) async fn spawn_primary(peaks: Reply) -> String {
    spawn_primary_with_nodes(peaks, HashMap::new()).await
}

/// Mock primary: `/mmr_peaks` always answers `peaks`; `/node` answers the
/// entry keyed by the requested `0x`-prefixed hash, or 404 for a hash it was
/// not given - as a real primary does for a hash it never stored.
pub(crate) async fn spawn_primary_with_nodes(
    peaks: Reply,
    nodes: HashMap<String, Reply>,
) -> String {
    let nodes = Arc::new(nodes);
    let app = Router::new()
        .route(
            "/mmr_peaks",
            get(move || {
                let peaks = peaks.clone();
                async move { render(&peaks) }
            }),
        )
        .route(
            "/node",
            get(move |Query(query): Query<NodeQuery>| {
                let nodes = Arc::clone(&nodes);
                async move {
                    render(
                        nodes
                            .get(&query.hash)
                            .unwrap_or(&status(StatusCode::NOT_FOUND)),
                    )
                }
            }),
        );

    // `bind` has already called listen(2), so the port accepts connections
    // before the serve task is first polled: no readiness wait is needed.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// An address with nothing listening on it: bind a port, then release it.
pub(crate) async fn dead_address() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    format!("http://{addr}")
}
