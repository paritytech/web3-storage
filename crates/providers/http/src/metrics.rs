// SPDX-License-Identifier: Apache-2.0

//! Prometheus metrics for the provider HTTP API.

use crate::ProviderState;
use axum::{
    extract::{MatchedPath, Request, State},
    http::Method,
    middleware::Next,
    response::Response,
};
use std::sync::Arc;
use std::time::Instant;
use substrate_prometheus_endpoint::{
    register, Counter, CounterVec, HistogramOpts, HistogramVec, Opts, PrometheusError, Registry,
    U64,
};

/// Request and client-traffic metrics of the HTTP API. The names carry no
/// binary prefix; the node's registry adds it.
#[derive(Clone, Debug)]
pub struct HttpMetrics {
    /// Completed requests by route, method, and status.
    requests: CounterVec<U64>,
    /// Request latency by route and method.
    request_duration: HistogramVec,
    /// Chunk-tree node bytes accepted by `PUT /node`.
    ///
    /// TODO: give replica sync its own traffic metrics (peer pulls, and the
    /// `/fetch_nodes` it serves), kept apart from these client counters.
    upload_bytes: Counter<U64>,
    /// Chunk-tree node bytes served by `GET /node` and `GET /read`.
    download_bytes: Counter<U64>,
    /// Connections that [`crate::server::serve`] closed because the client
    /// had `max_connections_per_ip` connections open.
    connections_over_client_limit: Counter<U64>,
}

impl HttpMetrics {
    /// Register every metric on `registry`.
    pub fn register(registry: &Registry) -> Result<Self, PrometheusError> {
        Ok(Self {
            requests: register(
                CounterVec::new(
                    Opts::new(
                        "http_requests_total",
                        "Completed HTTP requests by route, method, and status.",
                    ),
                    &["route", "method", "status"],
                )?,
                registry,
            )?,
            request_duration: register(
                HistogramVec::new(
                    HistogramOpts::new(
                        "http_request_duration_seconds",
                        "HTTP request latency by route and method.",
                    )
                    .buckets(vec![
                        0.005, 0.02, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0,
                    ]),
                    &["route", "method"],
                )?,
                registry,
            )?,
            upload_bytes: register(
                Counter::new(
                    "http_upload_bytes_total",
                    "Chunk-tree node bytes accepted from clients.",
                )?,
                registry,
            )?,
            download_bytes: register(
                Counter::new(
                    "http_download_bytes_total",
                    "Chunk-tree node bytes served to clients.",
                )?,
                registry,
            )?,
            connections_over_client_limit: register(
                Counter::new(
                    "http_connections_over_client_limit_total",
                    "Connections closed because the client was at the per-client connection limit.",
                )?,
                registry,
            )?,
        })
    }

    pub(crate) fn count_connection_over_client_limit(&self) {
        self.connections_over_client_limit.inc();
    }
}

/// Recording helpers for handlers; no-ops when metrics are disabled.
impl ProviderState {
    pub(crate) fn count_upload_bytes(&self, n: u64) {
        if let Some(metrics) = &self.metrics {
            metrics.upload_bytes.inc_by(n);
        }
    }

    pub(crate) fn count_download_bytes(&self, n: u64) {
        if let Some(metrics) = &self.metrics {
            metrics.download_bytes.inc_by(n);
        }
    }
}

/// Record the count and latency of every completed request. The middleware
/// does not record a request that the client drops before the response.
pub(crate) async fn track_http_metrics(
    State(state): State<Arc<ProviderState>>,
    request: Request,
    next: Next,
) -> Response {
    let Some(metrics) = &state.metrics else {
        return next.run(request).await;
    };

    // Labels take bounded values only: the route template (never the raw
    // URI) and a fixed method set (clients can send any method name).
    let matched = request.extensions().get::<MatchedPath>().cloned();
    let method = method_label(request.method());

    let started = Instant::now();
    let response = next.run(request).await;

    let route = matched.as_ref().map_or("unmatched", MatchedPath::as_str);
    metrics
        .request_duration
        .with_label_values(&[route, method])
        .observe(started.elapsed().as_secs_f64());
    metrics
        .requests
        .with_label_values(&[route, method, response.status().as_str()])
        .inc();

    response
}

/// The standard method name, or `other` for an extension method.
fn method_label(method: &Method) -> &'static str {
    match *method {
        Method::GET => "GET",
        Method::HEAD => "HEAD",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::DELETE => "DELETE",
        Method::CONNECT => "CONNECT",
        Method::OPTIONS => "OPTIONS",
        Method::TRACE => "TRACE",
        Method::PATCH => "PATCH",
        _ => "other",
    }
}
