// SPDX-License-Identifier: GPL-3.0-only

//! The node's Prometheus exporter.
//!
//! The node owns one registry and serves it on its own listener, never on the
//! API router. Each component defines its metrics next to the code it
//! measures and registers them here: the HTTP API (`provider_http::HttpMetrics`)
//! and the storage backend (`provider_storage::MeteredBackend`).

use provider_http::HttpMetrics;
use provider_storage::{MeteredBackend, StorageBackend};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use substrate_prometheus_endpoint::{register, Gauge, PrometheusError, Registry, F64};

/// Register the node's metrics and serve them on `addr`.
///
/// Returns the backend to run on, metered, and the HTTP API's metrics. If
/// registering fails, the node runs on `storage` as given, without metrics.
pub(crate) fn serve(
    addr: SocketAddr,
    storage: Arc<dyn StorageBackend>,
) -> (Arc<dyn StorageBackend>, Option<HttpMetrics>) {
    let registry = Registry::new();
    let registered = register_all(&registry, storage.clone());
    let (storage, http) = match registered {
        Ok((metered, http)) => (Arc::new(metered) as Arc<dyn StorageBackend>, http),
        Err(e) => {
            tracing::warn!("Failed to register Prometheus metrics ({e}); metrics disabled");
            return (storage, None);
        }
    };
    tokio::spawn(async move {
        if let Err(e) = substrate_prometheus_endpoint::init_prometheus(addr, registry).await {
            tracing::warn!("Prometheus exporter failed ({e}); metrics not served");
        }
    });
    (storage, Some(http))
}

fn register_all(
    registry: &Registry,
    storage: Arc<dyn StorageBackend>,
) -> Result<(MeteredBackend, HttpMetrics), PrometheusError> {
    // The standard process metric: the registry is not the default one, so
    // nothing else exports it. Registered during startup, close enough to the
    // process start.
    let started = register(
        Gauge::<F64>::new(
            "process_start_time_seconds",
            "Unix time the provider process started.",
        )?,
        registry,
    )?;
    started.set(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64()),
    );
    Ok((
        MeteredBackend::register(storage, registry)?,
        HttpMetrics::register(registry)?,
    ))
}
