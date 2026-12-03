// SPDX-License-Identifier: Apache-2.0

//! Prometheus metrics for the provider HTTP API.
//!
//! Storage-backend failures and commit durations are recorded by
//! `provider_storage::MeteredBackend` for every caller, not here.

use crate::ProviderState;
use axum::{
    extract::{MatchedPath, Request, State},
    middleware::Next,
    response::Response,
};
use prometheus::{
    HistogramOpts, HistogramVec, IntCounter, IntCounterVec, IntGauge, Opts, Registry,
};
use std::sync::Arc;
use std::time::Instant;

/// Request and client-traffic metrics of the HTTP API.
#[derive(Clone)]
pub struct HttpMetrics {
    /// Completed requests by matched route, method, and status.
    requests: IntCounterVec,
    /// Request latency by matched route.
    request_duration: HistogramVec,
    /// Requests currently being served.
    in_flight: IntGauge,
    /// Chunk-tree node bytes accepted by `PUT /node`.
    ///
    /// TODO: give replica sync its own traffic metrics (peer pulls, and the
    /// `/fetch_nodes` it serves), kept apart from these client counters.
    upload_bytes: IntCounter,
    /// Chunk-tree node bytes served by `GET /node` and `GET /read`.
    download_bytes: IntCounter,
}

impl HttpMetrics {
    /// Register every family on `registry`.
    pub fn register(registry: &Registry) -> Result<Self, prometheus::Error> {
        let metrics = Self {
            requests: IntCounterVec::new(
                Opts::new(
                    "provider_http_requests_total",
                    "Completed HTTP requests by matched route, method, and status.",
                ),
                &["route", "method", "status"],
            )?,
            request_duration: HistogramVec::new(
                HistogramOpts::new(
                    "provider_http_request_duration_seconds",
                    "HTTP request latency by matched route.",
                )
                .buckets(vec![
                    0.005, 0.02, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0,
                ]),
                &["route"],
            )?,
            in_flight: IntGauge::new(
                "provider_http_requests_in_flight",
                "HTTP requests currently being served.",
            )?,
            upload_bytes: IntCounter::new(
                "provider_http_upload_bytes_total",
                "Chunk-tree node bytes accepted from clients.",
            )?,
            download_bytes: IntCounter::new(
                "provider_http_download_bytes_total",
                "Chunk-tree node bytes served to clients.",
            )?,
        };
        registry.register(Box::new(metrics.requests.clone()))?;
        registry.register(Box::new(metrics.request_duration.clone()))?;
        registry.register(Box::new(metrics.in_flight.clone()))?;
        registry.register(Box::new(metrics.upload_bytes.clone()))?;
        registry.register(Box::new(metrics.download_bytes.clone()))?;
        Ok(metrics)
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

/// Record count, latency, and in-flight requests for every request.
pub(crate) async fn track_http_metrics(
    State(state): State<Arc<ProviderState>>,
    request: Request,
    next: Next,
) -> Response {
    let Some(metrics) = &state.metrics else {
        return next.run(request).await;
    };

    // Label with the route template, never the raw URI: raw paths and query
    // strings would blow up label cardinality.
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map_or("unmatched", MatchedPath::as_str)
        .to_owned();
    let method = request.method().clone();

    metrics.in_flight.inc();
    let started = Instant::now();
    let response = next.run(request).await;
    metrics.in_flight.dec();

    metrics
        .request_duration
        .with_label_values(&[&route])
        .observe(started.elapsed().as_secs_f64());
    metrics
        .requests
        .with_label_values(&[&route, method.as_str(), response.status().as_str()])
        .inc();

    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registering_twice_on_one_registry_fails() {
        let registry = Registry::new();
        assert!(HttpMetrics::register(&registry).is_ok());
        assert!(HttpMetrics::register(&registry).is_err());
    }
}
