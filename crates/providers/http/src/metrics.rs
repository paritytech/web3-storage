// SPDX-License-Identifier: Apache-2.0

//! Prometheus metrics for the provider HTTP API.
//!
//! The families live in a node-local [`Registry`] that the node serves on its
//! own listener (see `--prometheus-port`), never on the public API router.

use crate::ProviderState;
use axum::{
    extract::{MatchedPath, Request, State},
    middleware::Next,
    response::Response,
};
use prometheus::{
    core::{Collector, Desc},
    proto::MetricFamily,
    Gauge, Histogram, HistogramOpts, HistogramVec, IntCounter, IntCounterVec, IntGauge, Opts,
    Registry,
};
use provider_storage::StorageBackend;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// HTTP and data-path metrics recorded by the API layer.
#[derive(Clone)]
pub struct ProviderMetrics {
    /// Completed HTTP requests by matched route, method, and status.
    http_requests_total: IntCounterVec,
    /// HTTP request latency by matched route.
    http_request_duration_seconds: HistogramVec,
    /// Requests currently being served.
    http_requests_in_flight: IntGauge,
    /// Chunk-tree node bytes accepted by `PUT /node`.
    upload_bytes_total: IntCounter,
    /// Chunk-tree node bytes served by `GET /node` and `GET /read`.
    download_bytes_total: IntCounter,
    /// Requests that failed with a storage-backend error, by route and error
    /// variant.
    storage_errors_total: IntCounterVec,
    /// Duration of storage-backend MMR commits.
    commit_duration_seconds: Histogram,
}

impl ProviderMetrics {
    /// Register every family on `registry`, plus the scrape-time
    /// [`StorageCollector`] over `storage`.
    ///
    /// A failure only disables metrics (`None`), so the node keeps serving
    /// without them.
    pub fn register(registry: &Registry, storage: Arc<dyn StorageBackend>) -> Option<Self> {
        match Self::try_register(registry, storage) {
            Ok(metrics) => Some(metrics),
            Err(e) => {
                tracing::warn!("Failed to register Prometheus metrics ({e}); metrics disabled");
                None
            }
        }
    }

    fn try_register(
        registry: &Registry,
        storage: Arc<dyn StorageBackend>,
    ) -> Result<Self, prometheus::Error> {
        fn register<C: Collector + Clone + 'static>(
            registry: &Registry,
            collector: C,
        ) -> Result<C, prometheus::Error> {
            registry.register(Box::new(collector.clone()))?;
            Ok(collector)
        }

        let metrics = Self {
            http_requests_total: register(
                registry,
                IntCounterVec::new(
                    Opts::new(
                        "http_requests_total",
                        "Completed HTTP requests by matched route, method, and status.",
                    ),
                    &["route", "method", "status"],
                )?,
            )?,
            http_request_duration_seconds: register(
                registry,
                HistogramVec::new(
                    HistogramOpts::new(
                        "http_request_duration_seconds",
                        "HTTP request latency by matched route.",
                    )
                    .buckets(vec![
                        0.005, 0.02, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0,
                    ]),
                    &["route"],
                )?,
            )?,
            http_requests_in_flight: register(
                registry,
                IntGauge::new(
                    "http_requests_in_flight",
                    "Requests currently being served.",
                )?,
            )?,
            upload_bytes_total: register(
                registry,
                IntCounter::new(
                    "upload_bytes_total",
                    "Chunk-tree node bytes accepted by uploads.",
                )?,
            )?,
            download_bytes_total: register(
                registry,
                IntCounter::new(
                    "download_bytes_total",
                    "Chunk-tree node bytes served by downloads.",
                )?,
            )?,
            storage_errors_total: register(
                registry,
                IntCounterVec::new(
                    Opts::new(
                        "storage_errors_total",
                        "Requests that failed with a storage-backend error, by route and \
                         error variant.",
                    ),
                    &["route", "reason"],
                )?,
            )?,
            commit_duration_seconds: register(
                registry,
                Histogram::with_opts(
                    HistogramOpts::new(
                        "commit_duration_seconds",
                        "Duration of storage-backend MMR commits.",
                    )
                    .buckets(vec![0.001, 0.005, 0.025, 0.1, 0.25, 1.0, 2.5, 10.0]),
                )?,
            )?,
        };
        registry.register(Box::new(StorageCollector::new(storage)?))?;
        Ok(metrics)
    }
}

/// Recording helpers for handlers; all no-ops when metrics are disabled.
impl ProviderState {
    pub(crate) fn count_upload_bytes(&self, n: u64) {
        if let Some(metrics) = &self.metrics {
            metrics.upload_bytes_total.inc_by(n);
        }
    }

    pub(crate) fn count_download_bytes(&self, n: u64) {
        if let Some(metrics) = &self.metrics {
            metrics.download_bytes_total.inc_by(n);
        }
    }

    pub(crate) fn observe_commit_duration(&self, started: Instant) {
        if let Some(metrics) = &self.metrics {
            metrics
                .commit_duration_seconds
                .observe(started.elapsed().as_secs_f64());
        }
    }
}

/// Response extension [`crate::Error`] attaches when a storage-backend error
/// failed the request, so [`track_http_metrics`] can count it after the error
/// has become a response.
#[derive(Clone, Copy)]
pub(crate) struct StorageFailure(pub(crate) &'static str);

impl StorageFailure {
    /// Fixed low-cardinality `reason`: one value per backend error variant,
    /// never the error message. Exhaustive on purpose, so a new variant fails
    /// compilation until it gets a label.
    pub(crate) fn of(err: &provider_storage::Error) -> Self {
        use provider_storage::Error as E;
        Self(match err {
            E::NodeNotFound(_) => "node_not_found",
            E::CommitmentNotReproducible(_) => "commitment_not_reproducible",
            E::LeavesNotHeld { .. } => "leaves_not_held",
            E::ChildrenMissing(_) => "children_missing",
            E::InvalidChildCount(_) => "invalid_child_count",
            E::InvalidNode => "invalid_node",
            E::QuotaExceeded { .. } => "quota_exceeded",
            E::InvalidStartSeq { .. } => "invalid_start_seq",
            E::ChunkTooLarge { .. } => "chunk_too_large",
            E::ChunkIndexOutOfRange { .. } => "chunk_index_out_of_range",
            E::BucketNotFound(_) => "bucket_not_found",
            E::RootNotFound(_) => "root_not_found",
            E::BucketBusy(_) => "bucket_busy",
            E::TreeTooLarge { .. } => "tree_too_large",
            E::InvalidHash { .. } => "invalid_hash",
            E::NonCanonicalTree(_) => "non_canonical_tree",
            E::Serialization(_) => "serialization",
            E::Mmr(_) => "mmr",
            E::RocksDb(_) => "rocksdb",
            E::ColumnFamilyMissing(_) => "column_family_missing",
            E::IncompatibleFormat(_) => "incompatible_format",
            E::ChainMismatch { .. } => "chain_mismatch",
        })
    }
}

/// Record count, latency, in-flight requests, and storage-backend failures for
/// every request.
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

    metrics.http_requests_in_flight.inc();
    let started = Instant::now();
    let response = next.run(request).await;
    metrics.http_requests_in_flight.dec();

    metrics
        .http_request_duration_seconds
        .with_label_values(&[&route])
        .observe(started.elapsed().as_secs_f64());
    metrics
        .http_requests_total
        .with_label_values(&[&route, method.as_str(), response.status().as_str()])
        .inc();
    if let Some(StorageFailure(reason)) = response.extensions().get() {
        metrics
            .storage_errors_total
            .with_label_values(&[&route, reason])
            .inc();
    }

    response
}

/// Scrape-time gauges read from the storage backend, so the totals stay
/// correct without instrumenting every mutation path.
struct StorageCollector {
    storage: Arc<dyn StorageBackend>,
    storage_buckets: IntGauge,
    storage_nodes: IntGauge,
    storage_bytes: IntGauge,
    /// Constant. Exported here because the node registry is not the default
    /// one, so nothing else exports it.
    process_start_time_seconds: Gauge,
}

impl StorageCollector {
    fn new(storage: Arc<dyn StorageBackend>) -> Result<Self, prometheus::Error> {
        let process_start_time_seconds = Gauge::new(
            "process_start_time_seconds",
            "Unix time the provider process started.",
        )?;
        // Metrics are registered during node startup, close enough to the
        // process start.
        process_start_time_seconds.set(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0.0, |d| d.as_secs_f64()),
        );
        Ok(Self {
            storage,
            storage_buckets: IntGauge::new(
                "storage_buckets",
                "Buckets held by the storage backend.",
            )?,
            storage_nodes: IntGauge::new(
                "storage_nodes",
                "Nodes held by the storage backend, each counted once.",
            )?,
            storage_bytes: IntGauge::new(
                "storage_bytes",
                "Node bytes charged against bucket quotas.",
            )?,
            process_start_time_seconds,
        })
    }

    fn gauges(&self) -> [&dyn Collector; 4] {
        [
            &self.storage_buckets,
            &self.storage_nodes,
            &self.storage_bytes,
            &self.process_start_time_seconds,
        ]
    }
}

impl Collector for StorageCollector {
    fn desc(&self) -> Vec<&Desc> {
        self.gauges()
            .into_iter()
            .flat_map(Collector::desc)
            .collect()
    }

    fn collect(&self) -> Vec<MetricFamily> {
        let stats = self.storage.stats();
        self.storage_buckets.set(stats.buckets as i64);
        self.storage_nodes.set(stats.nodes as i64);
        self.storage_bytes.set(stats.bytes as i64);
        self.gauges()
            .into_iter()
            .flat_map(Collector::collect)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registering_twice_on_one_registry_disables_metrics() {
        let (storage, _dir) = provider_storage::temp_rocksdb();
        let registry = Registry::new();
        assert!(ProviderMetrics::register(&registry, storage.clone()).is_some());
        // A duplicate registration degrades to `None`, not a panic.
        assert!(ProviderMetrics::register(&registry, storage).is_none());
    }

    #[test]
    fn storage_gauges_follow_the_backend_at_scrape_time() {
        let (storage, _dir) = provider_storage::temp_rocksdb();
        let registry = Registry::new();
        ProviderMetrics::register(&registry, storage.clone()).unwrap();
        let gauge = |name: &str| {
            let families = registry.gather();
            let family = families.iter().find(|f| f.get_name() == name).unwrap();
            family.get_metric()[0].get_gauge().get_value()
        };

        assert_eq!(gauge("storage_buckets"), 0.0);
        assert_eq!(gauge("storage_nodes"), 0.0);
        assert_eq!(gauge("storage_bytes"), 0.0);
        assert!(gauge("process_start_time_seconds") > 0.0);

        // A change after registration shows on the next scrape.
        let data = b"metrics test data".to_vec();
        storage.init_bucket(1, u64::MAX).unwrap();
        storage
            .store_node(
                1,
                storage_primitives::hash_leaf(&data),
                provider_storage::ChunkTreeNode::Chunk(data.clone()),
            )
            .unwrap();

        assert_eq!(gauge("storage_buckets"), 1.0);
        assert_eq!(gauge("storage_nodes"), 1.0);
        assert_eq!(gauge("storage_bytes"), data.len() as f64);
    }
}
