// SPDX-License-Identifier: GPL-3.0-only

//! The node's Prometheus exporter.
//!
//! As on a Polkadot SDK node: one registry, served on its own listener (never
//! the API router), that prefixes every metric name with `provider_`;
//! components register their own metrics on it, and the node adds process and
//! storage totals read at scrape time.

use provider_http::HttpMetrics;
use provider_storage::StorageBackend;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use substrate_prometheus_endpoint::{
    prometheus::{
        core::{Collector, Desc},
        proto::MetricFamily,
        IntGauge,
    },
    register, Gauge, PrometheusError, Registry, F64,
};

/// Register the node's metrics and serve them on `addr`. Returns the HTTP
/// API's metrics, or `None` if registering failed.
pub(crate) fn serve(addr: SocketAddr, storage: Arc<dyn StorageBackend>) -> Option<HttpMetrics> {
    let registered = new_registry()
        .and_then(|registry| register_all(&registry, storage).map(|http| (registry, http)));
    let (registry, http) = match registered {
        Ok(registered) => registered,
        Err(e) => {
            tracing::warn!("Failed to register Prometheus metrics ({e}); metrics disabled");
            return None;
        }
    };
    tokio::spawn(async move {
        if let Err(e) = substrate_prometheus_endpoint::init_prometheus(addr, registry).await {
            tracing::warn!("Prometheus exporter failed ({e}); metrics not served");
        }
    });
    Some(http)
}

fn new_registry() -> Result<Registry, PrometheusError> {
    Registry::new_custom(Some("provider".into()), None)
}

fn register_all(
    registry: &Registry,
    storage: Arc<dyn StorageBackend>,
) -> Result<HttpMetrics, PrometheusError> {
    // Registered during startup, close enough to the process start.
    let started = register(
        Gauge::<F64>::new(
            "process_start_time_seconds",
            "Unix time the provider process started.",
        )?,
        registry,
    )?;
    if let Ok(since_epoch) = SystemTime::now().duration_since(UNIX_EPOCH) {
        started.set(since_epoch.as_secs_f64());
    }
    registry.register(Box::new(StorageTotals::new(storage)?))?;
    HttpMetrics::register(registry)
}

/// Storage backend totals, read from [`StorageBackend::stats`] at scrape time
/// so they stay correct without instrumenting every write. Each scrape does one
/// pass over the bucket rows.
struct StorageTotals {
    storage: Arc<dyn StorageBackend>,
    buckets: IntGauge,
    nodes: IntGauge,
    bytes: IntGauge,
}

impl StorageTotals {
    fn new(storage: Arc<dyn StorageBackend>) -> Result<Self, PrometheusError> {
        Ok(Self {
            storage,
            buckets: IntGauge::new("storage_buckets", "Buckets held.")?,
            nodes: IntGauge::new("storage_nodes", "Nodes held, each counted once.")?,
            bytes: IntGauge::new("storage_bytes", "Node bytes charged against bucket quotas.")?,
        })
    }

    fn gauges(&self) -> [&IntGauge; 3] {
        [&self.buckets, &self.nodes, &self.bytes]
    }
}

impl Collector for StorageTotals {
    fn desc(&self) -> Vec<&Desc> {
        self.gauges()
            .into_iter()
            .flat_map(Collector::desc)
            .collect()
    }

    fn collect(&self) -> Vec<MetricFamily> {
        let stats = self.storage.stats();
        self.buckets.set(stats.buckets as i64);
        self.nodes.set(stats.nodes as i64);
        self.bytes.set(stats.bytes as i64);
        self.gauges()
            .into_iter()
            .flat_map(Collector::collect)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use substrate_prometheus_endpoint::prometheus::TextEncoder;

    #[test]
    fn storage_totals_follow_the_backend_at_scrape_time() {
        let (storage, _dir) = provider_storage::temp_rocksdb();
        let registry = new_registry().unwrap();
        register_all(&registry, storage.clone()).unwrap();
        // Duplicate registration fails rather than panicking.
        assert!(register_all(&registry, storage.clone()).is_err());
        let scrape = || {
            TextEncoder::new()
                .encode_to_string(&registry.gather())
                .unwrap()
        };
        assert!(scrape().contains("provider_storage_buckets 0\n"));
        assert!(scrape().contains("provider_process_start_time_seconds "));

        // A write after registration shows on the next scrape.
        let data = b"metrics test data".to_vec();
        storage.init_bucket(1, u64::MAX).unwrap();
        storage
            .store_node(
                1,
                storage_primitives::hash_leaf(&data),
                provider_storage::ChunkTreeNode::Chunk(data.clone()),
            )
            .unwrap();

        let scrape = scrape();
        for line in [
            "provider_storage_buckets 1".to_string(),
            "provider_storage_nodes 1".to_string(),
            format!("provider_storage_bytes {}", data.len()),
        ] {
            assert!(
                scrape.lines().any(|l| l == line),
                "missing {line}\n{scrape}"
            );
        }
    }
}
