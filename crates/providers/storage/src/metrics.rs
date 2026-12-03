// SPDX-License-Identifier: Apache-2.0

//! Prometheus metrics for the storage backend.
//!
//! [`MeteredBackend`] wraps the node's backend once, so every caller (the
//! HTTP API, replica sync, the challenge responder) is measured without
//! instrumenting each call site.

use crate::backend::{
    BucketInfo, ChunkRead, ChunkTreeNode, CommitOutcome, DeletionReceipt, EraseOutcome, NodeShape,
    PrunedRangeInfo, StorageBackend, StorageStats,
};
use crate::error::Error;
use prometheus::{
    core::{Collector, Desc},
    proto::MetricFamily,
    Histogram, HistogramOpts, IntCounterVec, IntGauge, Opts, Registry,
};
use sp_core::H256;
use std::sync::Arc;
use std::time::Instant;
use storage_primitives::{BucketId, Commitment, MmrProof};

/// A [`StorageBackend`] that records failures and commit durations of the
/// backend it wraps.
pub struct MeteredBackend {
    inner: Arc<dyn StorageBackend>,
    /// Failed calls by operation and [`Error::kind`].
    errors: IntCounterVec,
    /// Duration of MMR commits.
    commit_duration: Histogram,
}

impl MeteredBackend {
    /// Wrap `inner`, registering its metrics and the scrape-time totals
    /// (buckets, nodes, bytes) on `registry`.
    pub fn register(
        inner: Arc<dyn StorageBackend>,
        registry: &Registry,
    ) -> Result<Self, prometheus::Error> {
        let errors = IntCounterVec::new(
            Opts::new(
                "provider_storage_errors_total",
                "Failed storage-backend calls by operation and error kind.",
            ),
            &["op", "kind"],
        )?;
        let commit_duration = Histogram::with_opts(
            HistogramOpts::new(
                "provider_storage_commit_duration_seconds",
                "Duration of storage-backend MMR commits.",
            )
            .buckets(vec![0.001, 0.005, 0.025, 0.1, 0.25, 1.0, 2.5, 10.0]),
        )?;
        registry.register(Box::new(errors.clone()))?;
        registry.register(Box::new(commit_duration.clone()))?;
        registry.register(Box::new(TotalsCollector::new(inner.clone())?))?;
        Ok(Self {
            inner,
            errors,
            commit_duration,
        })
    }

    /// Count `result` under `op` if it failed, and pass it through.
    fn observe<T>(&self, op: &str, result: Result<T, Error>) -> Result<T, Error> {
        if let Err(e) = &result {
            self.errors.with_label_values(&[op, e.kind()]).inc();
        }
        result
    }
}

impl StorageBackend for MeteredBackend {
    fn init_bucket(&self, bucket_id: BucketId, max_bytes: u64) -> Result<(), Error> {
        self.observe("init_bucket", self.inner.init_bucket(bucket_id, max_bytes))
    }

    fn get_bucket(&self, bucket_id: BucketId) -> Result<Option<BucketInfo>, Error> {
        self.observe("get_bucket", self.inner.get_bucket(bucket_id))
    }

    fn bucket_ids(&self) -> Vec<BucketId> {
        self.inner.bucket_ids()
    }

    fn stats(&self) -> StorageStats {
        self.inner.stats()
    }

    fn store_node(
        &self,
        bucket_id: BucketId,
        expected_hash: H256,
        node: ChunkTreeNode,
    ) -> Result<(), Error> {
        self.observe(
            "store_node",
            self.inner.store_node(bucket_id, expected_hash, node),
        )
    }

    fn get_node(&self, hash: &H256) -> Result<Option<ChunkTreeNode>, Error> {
        self.observe("get_node", self.inner.get_node(hash))
    }

    fn node_shape(&self, hash: &H256) -> Result<Option<NodeShape>, Error> {
        self.observe("node_shape", self.inner.node_shape(hash))
    }

    fn check_exists(
        &self,
        bucket_id: BucketId,
        hashes: &[H256],
    ) -> Result<(Vec<H256>, Vec<H256>), Error> {
        self.observe("check_exists", self.inner.check_exists(bucket_id, hashes))
    }

    fn commit(&self, bucket_id: BucketId, data_roots: Vec<H256>) -> Result<CommitOutcome, Error> {
        let started = Instant::now();
        let result = self.inner.commit(bucket_id, data_roots);
        if result.is_ok() {
            self.commit_duration
                .observe(started.elapsed().as_secs_f64());
        }
        self.observe("commit", result)
    }

    // The provided methods are forwarded too, so they run on the wrapped
    // backend (its overrides included) and fail under their own name.

    fn max_tree_walk_visits(&self) -> u64 {
        self.inner.max_tree_walk_visits()
    }

    fn walk_tree(&self, root: H256, visit: &mut dyn FnMut(H256, &NodeShape)) -> Result<(), Error> {
        self.observe("walk_tree", self.inner.walk_tree(root, visit))
    }

    fn walk_canonical_tree(
        &self,
        root: H256,
        chunk_count: u64,
        visit: &mut dyn FnMut(H256),
    ) -> Result<(), Error> {
        self.observe(
            "walk_canonical_tree",
            self.inner.walk_canonical_tree(root, chunk_count, visit),
        )
    }

    fn collect_leaves(&self, root: H256) -> Result<Vec<(H256, usize)>, Error> {
        self.observe("collect_leaves", self.inner.collect_leaves(root))
    }

    fn canonical_data_size(&self, root: H256) -> Result<u64, Error> {
        self.observe("canonical_data_size", self.inner.canonical_data_size(root))
    }

    fn get_chunk_at_index(
        &self,
        data_root: H256,
        chunk_index: u64,
    ) -> Result<(Vec<u8>, Vec<H256>), Error> {
        self.observe(
            "get_chunk_at_index",
            self.inner.get_chunk_at_index(data_root, chunk_index),
        )
    }

    fn read_chunks(
        &self,
        data_root: H256,
        start: u64,
        max_chunks: u64,
        max_bytes: u64,
    ) -> Result<ChunkRead, Error> {
        self.observe(
            "read_chunks",
            self.inner
                .read_chunks(data_root, start, max_chunks, max_bytes),
        )
    }

    fn read_range(
        &self,
        data_root: H256,
        offset: u64,
        length: u64,
        max_chunks: u64,
        max_bytes: u64,
    ) -> Result<ChunkRead, Error> {
        self.observe(
            "read_range",
            self.inner
                .read_range(data_root, offset, length, max_chunks, max_bytes),
        )
    }

    fn delete_before(&self, bucket_id: BucketId, new_start_seq: u64) -> Result<Commitment, Error> {
        self.observe(
            "delete_before",
            self.inner.delete_before(bucket_id, new_start_seq),
        )
    }

    fn attach_deletion_receipt(
        &self,
        bucket_id: BucketId,
        receipt: DeletionReceipt,
    ) -> Result<(), Error> {
        self.observe(
            "attach_deletion_receipt",
            self.inner.attach_deletion_receipt(bucket_id, receipt),
        )
    }

    fn deletion_receipt_covering(
        &self,
        bucket_id: BucketId,
        seq: u64,
    ) -> Result<Option<DeletionReceipt>, Error> {
        self.observe(
            "deletion_receipt_covering",
            self.inner.deletion_receipt_covering(bucket_id, seq),
        )
    }

    fn init_bucket_or_set_quota(&self, bucket_id: BucketId, max_bytes: u64) -> Result<(), Error> {
        self.observe(
            "init_bucket_or_set_quota",
            self.inner.init_bucket_or_set_quota(bucket_id, max_bytes),
        )
    }

    fn pruned_ranges(&self, bucket_id: BucketId) -> Result<Vec<PrunedRangeInfo>, Error> {
        self.observe("pruned_ranges", self.inner.pruned_ranges(bucket_id))
    }

    fn is_condemned(&self, bucket_id: BucketId) -> Result<bool, Error> {
        self.observe("is_condemned", self.inner.is_condemned(bucket_id))
    }

    fn erase_pruned_range(
        &self,
        bucket_id: BucketId,
        first_seq: u64,
    ) -> Result<EraseOutcome, Error> {
        self.observe(
            "erase_pruned_range",
            self.inner.erase_pruned_range(bucket_id, first_seq),
        )
    }

    fn condemn_bucket(&self, bucket_id: BucketId) -> Result<(), Error> {
        self.observe("condemn_bucket", self.inner.condemn_bucket(bucket_id))
    }

    fn get_mmr_proof_for_commitment(
        &self,
        bucket_id: BucketId,
        commitment: &Commitment,
        leaf_index: u64,
    ) -> Result<MmrProof, Error> {
        self.observe(
            "get_mmr_proof_for_commitment",
            self.inner
                .get_mmr_proof_for_commitment(bucket_id, commitment, leaf_index),
        )
    }

    fn get_mmr_peaks(&self, bucket_id: BucketId) -> Result<(H256, Vec<H256>), Error> {
        self.observe("get_mmr_peaks", self.inner.get_mmr_peaks(bucket_id))
    }
}

/// Backend totals, read at scrape time so they stay correct without
/// instrumenting every mutation path. A scrape walks the per-bucket counters
/// (see [`StorageBackend::stats`]).
struct TotalsCollector {
    storage: Arc<dyn StorageBackend>,
    buckets: IntGauge,
    nodes: IntGauge,
    bytes: IntGauge,
}

impl TotalsCollector {
    fn new(storage: Arc<dyn StorageBackend>) -> Result<Self, prometheus::Error> {
        Ok(Self {
            storage,
            buckets: IntGauge::new("provider_storage_buckets", "Buckets held.")?,
            nodes: IntGauge::new("provider_storage_nodes", "Nodes held, each counted once.")?,
            bytes: IntGauge::new(
                "provider_storage_bytes",
                "Node bytes charged against bucket quotas.",
            )?,
        })
    }

    fn gauges(&self) -> [&IntGauge; 3] {
        [&self.buckets, &self.nodes, &self.bytes]
    }
}

impl Collector for TotalsCollector {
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

    fn value(registry: &Registry, name: &str, labels: &[&str]) -> f64 {
        let families = registry.gather();
        let family = families
            .iter()
            .find(|f| f.get_name() == name)
            .unwrap_or_else(|| panic!("missing family {name}"));
        let metric = family
            .get_metric()
            .iter()
            .find(|m| {
                labels
                    .iter()
                    .all(|v| m.get_label().iter().any(|l| l.get_value() == *v))
            })
            .unwrap_or_else(|| panic!("no series in {name} matching {labels:?}"));
        match family.get_field_type() {
            prometheus::proto::MetricType::COUNTER => metric.get_counter().get_value(),
            prometheus::proto::MetricType::HISTOGRAM => {
                metric.get_histogram().get_sample_count() as f64
            }
            _ => metric.get_gauge().get_value(),
        }
    }

    #[test]
    fn records_failures_commits_and_totals() {
        let (inner, _dir) = crate::temp_rocksdb();
        let registry = Registry::new();
        let storage = MeteredBackend::register(inner, &registry).unwrap();

        assert_eq!(value(&registry, "provider_storage_buckets", &[]), 0.0);

        let data = b"metered chunk".to_vec();
        let hash = storage_primitives::hash_leaf(&data);
        storage.init_bucket(1, u64::MAX).unwrap();
        storage
            .store_node(1, hash, ChunkTreeNode::Chunk(data.clone()))
            .unwrap();
        storage.commit(1, vec![hash]).unwrap();
        // A failure is counted under the call the caller made.
        assert!(matches!(
            storage.get_mmr_peaks(7),
            Err(Error::BucketNotFound(7))
        ));

        assert_eq!(
            value(
                &registry,
                "provider_storage_errors_total",
                &["get_mmr_peaks", "bucket_not_found"]
            ),
            1.0
        );
        assert_eq!(
            value(&registry, "provider_storage_commit_duration_seconds", &[]),
            1.0
        );
        // The totals follow the backend at scrape time.
        assert_eq!(value(&registry, "provider_storage_buckets", &[]), 1.0);
        assert_eq!(value(&registry, "provider_storage_nodes", &[]), 1.0);
        assert_eq!(
            value(&registry, "provider_storage_bytes", &[]),
            data.len() as f64
        );
    }

    #[test]
    fn registering_twice_on_one_registry_fails() {
        let (inner, _dir) = crate::temp_rocksdb();
        let registry = Registry::new();
        assert!(MeteredBackend::register(inner.clone(), &registry).is_ok());
        assert!(MeteredBackend::register(inner, &registry).is_err());
    }
}
