// SPDX-License-Identifier: GPL-3.0-only

//! Startup catch-up: rebuild the local bucket rows from this provider's
//! on-chain agreements.

use crate::chain_connection::{self, ChainWatch};
use crate::subxt_client::{fetch_current_anchor_block, subxt_account};
use provider_events::{BlockEvent, BlockEventRx};
use provider_storage::StorageBackend;
use provider_types::ChainClientError;
use sp_runtime::AccountId32;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use storage_primitives::BucketId;
use tokio::sync::broadcast::error::RecvError;

/// Delay before retrying a failed sweep. Equals the chain-state coordinator's
/// reconnect delay: the usual cause of a failure is the chain not being
/// connected yet.
pub const SWEEP_RETRY_DELAY: Duration = Duration::from_secs(5);

/// One of this provider's agreements, as the sweep needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderAgreement {
    pub bucket_id: BucketId,
    /// Quota in bytes.
    pub max_bytes: u64,
    /// Anchor block the agreement expires at.
    pub expires_at: u32,
}

/// This provider's agreements and the anchor block, read at one finalized block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgreementSnapshot {
    pub anchor_block: u32,
    pub agreements: Vec<ProviderAgreement>,
}

/// Chain read the sweep depends on.
#[async_trait::async_trait]
pub trait AgreementSource: Send + Sync {
    /// Read the agreements and the anchor block at one finalized block.
    async fn agreements(&self) -> Result<AgreementSnapshot, ChainClientError>;
}

/// What one sweep did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub anchor_block: u32,
    /// Buckets whose row the sweep created.
    pub created: Vec<BucketId>,
    /// Buckets that already had a row; the sweep set their quota.
    pub existing: Vec<BucketId>,
    /// Agreements past `expires_at` at `anchor_block`.
    pub expired: Vec<BucketId>,
    /// Local buckets with no agreement on chain.
    pub orphaned: Vec<BucketId>,
}

/// Bring every local bucket row in line with this provider's agreements:
/// create missing rows and set quotas. Reports expired and orphaned buckets;
/// deletes nothing.
pub async fn sweep(
    storage: &dyn StorageBackend,
    source: &dyn AgreementSource,
) -> Result<SweepReport, ChainClientError> {
    let AgreementSnapshot {
        anchor_block,
        agreements,
    } = source.agreements().await?;
    let local: HashSet<BucketId> = storage.bucket_ids().into_iter().collect();
    let mut report = SweepReport {
        anchor_block,
        ..SweepReport::default()
    };

    for agreement in &agreements {
        let bucket_id = agreement.bucket_id;
        storage
            .init_bucket_or_set_quota(bucket_id, agreement.max_bytes)
            .map_err(|e| ChainClientError::query("local bucket", e))?;
        if local.contains(&bucket_id) {
            report.existing.push(bucket_id);
        } else {
            report.created.push(bucket_id);
        }
        if agreement.expires_at <= anchor_block {
            report.expired.push(bucket_id);
        }
    }

    let with_agreement: HashSet<BucketId> = agreements.iter().map(|a| a.bucket_id).collect();
    report.orphaned = local
        .into_iter()
        .filter(|bucket_id| !with_agreement.contains(bucket_id))
        .collect();
    report.orphaned.sort_unstable();
    Ok(report)
}

/// [`AgreementSource`] over the node's shared chain connection.
pub struct ChainAgreementSource {
    chain_rx: ChainWatch,
    provider_account: AccountId32,
}

impl ChainAgreementSource {
    pub fn new(chain_rx: ChainWatch, provider_account: AccountId32) -> Self {
        Self {
            chain_rx,
            provider_account,
        }
    }
}

#[async_trait::async_trait]
impl AgreementSource for ChainAgreementSource {
    async fn agreements(&self) -> Result<AgreementSnapshot, ChainClientError> {
        let at = chain_connection::current_api(&self.chain_rx)
            .map_err(|e| ChainClientError::query("chain connection", e))?
            .at_current_block()
            .await
            .map_err(|e| ChainClientError::query("current block", e))?;
        let anchor_block = fetch_current_anchor_block(&at).await?;
        let agreements = at
            .runtime_apis()
            .call(
                storage_subxt::api::runtime_apis()
                    .storage_provider_api()
                    .provider_agreements(subxt_account(&self.provider_account))
                    .unvalidated(),
            )
            .await
            .map_err(|e| ChainClientError::query("provider agreements", e))?
            .into_iter()
            .map(|a| ProviderAgreement {
                bucket_id: a.bucket_id,
                max_bytes: a.max_bytes,
                expires_at: a.expires_at,
            })
            .collect();
        Ok(AgreementSnapshot {
            anchor_block,
            agreements,
        })
    }
}

/// Sweep on every `Resubscribed` or lag, retrying a failed sweep after
/// [`SWEEP_RETRY_DELAY`], and call `on_swept` after each successful sweep.
/// Returns when the event channel closes.
pub async fn catch_up(
    mut events: BlockEventRx,
    storage: Arc<dyn StorageBackend>,
    source: Arc<dyn AgreementSource>,
    on_swept: impl Fn(&SweepReport) + Send + 'static,
) {
    loop {
        match events.recv().await {
            Ok(BlockEvent::Resubscribed { .. }) | Err(RecvError::Lagged(_)) => {}
            Ok(_) => continue,
            Err(RecvError::Closed) => return,
        }
        loop {
            match sweep(storage.as_ref(), source.as_ref()).await {
                Ok(report) => {
                    tracing::info!(
                        anchor_block = report.anchor_block,
                        created = ?report.created,
                        existing = ?report.existing,
                        expired = ?report.expired,
                        orphaned = ?report.orphaned,
                        "agreement sweep done"
                    );
                    on_swept(&report);
                    break;
                }
                Err(e) => {
                    tracing::warn!("agreement sweep failed, retrying: {e}");
                    tokio::time::sleep(SWEEP_RETRY_DELAY).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use provider_events::BlockEvent;
    use provider_storage::{temp_rocksdb, ChunkTreeNode, Error as StorageError};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use storage_primitives::hash_leaf;

    /// Source returning a fixed snapshot, or failing while `fail` is set.
    struct MockSource {
        snapshot: AgreementSnapshot,
        fail: AtomicBool,
        calls: AtomicUsize,
    }

    impl MockSource {
        fn new(anchor_block: u32, agreements: Vec<ProviderAgreement>) -> Arc<Self> {
            Arc::new(Self {
                snapshot: AgreementSnapshot {
                    anchor_block,
                    agreements,
                },
                fail: AtomicBool::new(false),
                calls: AtomicUsize::new(0),
            })
        }
    }

    #[async_trait::async_trait]
    impl AgreementSource for MockSource {
        async fn agreements(&self) -> Result<AgreementSnapshot, ChainClientError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail.load(Ordering::SeqCst) {
                return Err(ChainClientError::query("agreements", "chain unreachable"));
            }
            Ok(self.snapshot.clone())
        }
    }

    fn agreement(bucket_id: BucketId, max_bytes: u64, expires_at: u32) -> ProviderAgreement {
        ProviderAgreement {
            bucket_id,
            max_bytes,
            expires_at,
        }
    }

    /// Storing 8 bytes into the bucket fails with `QuotaExceeded` iff the
    /// quota is below 8.
    fn quota_rejects_eight_bytes(storage: &dyn StorageBackend, bucket_id: BucketId) -> bool {
        let data = vec![9u8; 8];
        matches!(
            storage.store_node(bucket_id, hash_leaf(&data), ChunkTreeNode::Chunk(data)),
            Err(StorageError::QuotaExceeded { .. })
        )
    }

    #[tokio::test]
    async fn sweep_creates_missing_rows_and_sets_quotas() {
        let (storage, _dir) = temp_rocksdb();
        // Row left over from before the node went offline, with an old quota.
        storage.init_bucket(2, u64::MAX).unwrap();
        let source = MockSource::new(100, vec![agreement(1, 4, 500), agreement(2, 4, 500)]);

        let report = sweep(storage.as_ref(), source.as_ref()).await.unwrap();

        assert_eq!(report.created, vec![1]);
        assert_eq!(report.existing, vec![2]);
        assert!(storage.get_bucket(1).unwrap().is_some());
        assert!(quota_rejects_eight_bytes(storage.as_ref(), 1));
        assert!(quota_rejects_eight_bytes(storage.as_ref(), 2));
    }

    #[tokio::test]
    async fn sweep_reports_expired_and_orphaned_without_touching_them() {
        let (storage, _dir) = temp_rocksdb();
        storage.init_bucket(7, u64::MAX).unwrap();
        let source = MockSource::new(
            100,
            vec![
                agreement(1, 1000, 100),
                agreement(2, 1000, 99),
                agreement(3, 1000, 101),
            ],
        );

        let report = sweep(storage.as_ref(), source.as_ref()).await.unwrap();

        // expires_at == anchor_block already counts as expired.
        assert_eq!(report.expired, vec![1, 2]);
        assert_eq!(report.orphaned, vec![7]);
        assert_eq!(report.anchor_block, 100);
        // Expired agreements still get their row; the orphan keeps its row
        // and its unlimited quota.
        assert!(storage.get_bucket(1).unwrap().is_some());
        assert!(storage.get_bucket(7).unwrap().is_some());
        assert!(!quota_rejects_eight_bytes(storage.as_ref(), 7));
    }

    #[tokio::test]
    async fn sweep_does_not_revive_a_condemned_bucket() {
        let (storage, _dir) = temp_rocksdb();
        storage.init_bucket(1, u64::MAX).unwrap();
        let data = vec![1u8; 8];
        let hash = hash_leaf(&data);
        storage
            .store_node(1, hash, ChunkTreeNode::Chunk(data))
            .unwrap();
        storage.commit(1, vec![hash]).unwrap();
        storage.condemn_bucket(1).unwrap();
        let source = MockSource::new(100, vec![agreement(1, 1000, 500)]);

        sweep(storage.as_ref(), source.as_ref()).await.unwrap();

        assert!(storage.is_condemned(1).unwrap());
    }

    #[tokio::test]
    async fn sweep_fails_when_the_chain_read_fails() {
        let (storage, _dir) = temp_rocksdb();
        let source = MockSource::new(100, vec![agreement(1, 1000, 500)]);
        source.fail.store(true, Ordering::SeqCst);

        assert!(sweep(storage.as_ref(), source.as_ref()).await.is_err());
        assert!(storage.get_bucket(1).unwrap().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn catch_up_waits_for_resubscribed_and_retries_until_a_sweep_succeeds() {
        let (storage, _dir) = temp_rocksdb();
        let source = MockSource::new(100, vec![agreement(1, 1000, 500)]);
        source.fail.store(true, Ordering::SeqCst);
        let (events_tx, events_rx) = tokio::sync::broadcast::channel(16);
        let swept = Arc::new(AtomicUsize::new(0));
        let swept_in_task = swept.clone();
        tokio::spawn(catch_up(
            events_rx,
            storage.clone(),
            source.clone(),
            move |_| {
                swept_in_task.fetch_add(1, Ordering::SeqCst);
            },
        ));

        // No sweep before the follower reports a (re)connect.
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(source.calls.load(Ordering::SeqCst), 0);

        // A failing sweep is retried, and reports nothing.
        events_tx
            .send(BlockEvent::Resubscribed { at_block: 1 })
            .unwrap();
        tokio::time::sleep(SWEEP_RETRY_DELAY * 3).await;
        assert!(source.calls.load(Ordering::SeqCst) >= 3);
        assert_eq!(swept.load(Ordering::SeqCst), 0);

        // The next retry succeeds.
        source.fail.store(false, Ordering::SeqCst);
        tokio::time::sleep(SWEEP_RETRY_DELAY * 2).await;
        assert_eq!(swept.load(Ordering::SeqCst), 1);
        assert!(storage.get_bucket(1).unwrap().is_some());

        // A later reconnect sweeps again.
        events_tx
            .send(BlockEvent::Resubscribed { at_block: 9 })
            .unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(swept.load(Ordering::SeqCst), 2);
    }
}
