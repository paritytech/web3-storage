// SPDX-License-Identifier: GPL-3.0-only

//! Periodic claim of this provider's agreements past the settlement window.
//!
//! One pass lists the claimable agreements and claims them in batches of at
//! most [`MAX_CLAIMS_PER_BATCH`]. The task runs apart from the challenge
//! responder and the replica sync. It shares only the transaction submission
//! with them, one batch at a time: when a challenge response or a sync
//! confirmation arrives during a pass, the node submits it after the batch
//! in progress and before the next batch.

use provider_types::ChainClientError;
use std::time::Duration;
use storage_primitives::BucketId;

/// Maximum number of claims in one batch.
///
/// A rough estimate from the benchmarked weights, not a measurement: one
/// `claim_expired_agreement` costs about 1 ms of ref time and 6 KB of proof
/// size, and a block accepts about 1.5 s and 7.5 MiB of normal transactions,
/// so about 1,200 claims fit in one transaction. 16 claims use about 1% of a
/// block. A larger backlog takes more batches.
pub(crate) const MAX_CLAIMS_PER_BATCH: usize = 16;

/// Delay before the next pass after one failed pass. Each further
/// consecutive failure doubles the delay, up to the configured interval.
const RETRY_INTERVAL: Duration = Duration::from_secs(600);

/// The wait after the `failures`-th consecutive failed pass.
fn retry_delay(failures: u32, interval: Duration) -> Duration {
    let factor = 1u32
        .checked_shl(failures.saturating_sub(1))
        .unwrap_or(u32::MAX);
    RETRY_INTERVAL.saturating_mul(factor).min(interval)
}

/// Chain access of the claim task.
#[async_trait::async_trait]
pub(crate) trait AgreementClaimChainClient: Send + Sync {
    /// The buckets with an agreement of this provider past the settlement
    /// window.
    async fn claimable_buckets(&self) -> Result<Vec<BucketId>, ChainClientError>;

    /// Claim the agreements of `buckets` in one transaction. Skips a bucket
    /// with an open challenge, because the pallet rejects that claim. A claim
    /// that the chain rejects inside the transaction is not an error.
    async fn claim(&self, buckets: &[BucketId]) -> Result<(), ChainClientError>;
}

/// Run a claim pass, wait `interval`, repeat. The first pass runs at once.
/// After a failed pass the wait is [`retry_delay`].
pub(crate) async fn run(client: impl AgreementClaimChainClient, interval: Duration) {
    let mut failures = 0;
    loop {
        let delay = match claim_pass(&client).await {
            Ok(listed) => {
                failures = 0;
                if listed > 0 {
                    tracing::info!(listed, "expired agreement claim pass finished");
                }
                interval
            }
            Err(e) => {
                failures += 1;
                let delay = retry_delay(failures, interval);
                tracing::warn!(
                    "claiming expired agreements failed, next attempt in {}s: {e}",
                    delay.as_secs()
                );
                delay
            }
        };
        tokio::time::sleep(delay).await;
    }
}

/// List the claimable agreements and claim them batch by batch. Returns the
/// number of listed agreements. Stops at the first failed batch: the next
/// pass lists again, so it retries only the agreements that are still
/// claimable.
async fn claim_pass(client: &impl AgreementClaimChainClient) -> Result<usize, ChainClientError> {
    let buckets = client.claimable_buckets().await?;
    for batch in buckets.chunks(MAX_CLAIMS_PER_BATCH) {
        client.claim(batch).await?;
    }
    Ok(buckets.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    const INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);
    const SECOND: Duration = Duration::from_secs(1);

    /// Answers each listing with the next entry of `listings` (`None` is a
    /// failed read, no entry is an empty list) and records every call.
    #[derive(Clone, Default)]
    struct MockClient {
        listings: Arc<Mutex<VecDeque<Option<Vec<BucketId>>>>>,
        list_calls: Arc<Mutex<usize>>,
        claims: Arc<Mutex<Vec<Vec<BucketId>>>>,
        /// The 1-based claim call that fails.
        failing_claim: Option<usize>,
    }

    impl MockClient {
        fn with_listings(listings: impl IntoIterator<Item = Option<Vec<BucketId>>>) -> Self {
            Self {
                listings: Arc::new(Mutex::new(listings.into_iter().collect())),
                ..Default::default()
            }
        }

        fn list_calls(&self) -> usize {
            *self.list_calls.lock().unwrap()
        }

        fn claims(&self) -> Vec<Vec<BucketId>> {
            self.claims.lock().unwrap().clone()
        }
    }

    #[async_trait::async_trait]
    impl AgreementClaimChainClient for MockClient {
        async fn claimable_buckets(&self) -> Result<Vec<BucketId>, ChainClientError> {
            *self.list_calls.lock().unwrap() += 1;
            match self.listings.lock().unwrap().pop_front() {
                Some(Some(buckets)) => Ok(buckets),
                Some(None) => Err(ChainClientError::query("provider agreements", "no chain")),
                None => Ok(Vec::new()),
            }
        }

        async fn claim(&self, buckets: &[BucketId]) -> Result<(), ChainClientError> {
            let mut claims = self.claims.lock().unwrap();
            claims.push(buckets.to_vec());
            if self.failing_claim == Some(claims.len()) {
                return Err(ChainClientError::tx_submit("claim batch", "no chain"));
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn pass_claims_a_backlog_in_batches() {
        let buckets: Vec<BucketId> = (0..2 * MAX_CLAIMS_PER_BATCH as BucketId + 3).collect();
        let client = MockClient::with_listings([Some(buckets.clone())]);

        assert_eq!(claim_pass(&client).await.unwrap(), buckets.len());

        let claims = client.claims();
        assert_eq!(
            claims.iter().map(Vec::len).collect::<Vec<_>>(),
            vec![MAX_CLAIMS_PER_BATCH, MAX_CLAIMS_PER_BATCH, 3]
        );
        assert_eq!(claims.concat(), buckets);
    }

    #[tokio::test]
    async fn pass_stops_at_the_first_failed_batch() {
        let buckets: Vec<BucketId> = (0..3 * MAX_CLAIMS_PER_BATCH as BucketId).collect();
        let client = MockClient {
            failing_claim: Some(2),
            ..MockClient::with_listings([Some(buckets)])
        };

        assert!(claim_pass(&client).await.is_err());
        assert_eq!(client.claims().len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn next_pass_runs_after_the_interval() {
        let client = MockClient::with_listings([Some(vec![1]), Some(vec![2])]);
        let task = tokio::spawn(run(client.clone(), INTERVAL));

        tokio::time::sleep(INTERVAL - SECOND).await;
        assert_eq!(client.claims(), vec![vec![1]]);

        tokio::time::sleep(2 * SECOND).await;
        assert_eq!(client.claims(), vec![vec![1], vec![2]]);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn retry_after_a_failed_listing_precedes_the_interval() {
        let client = MockClient::with_listings([None, Some(vec![1])]);
        let task = tokio::spawn(run(client.clone(), INTERVAL));

        tokio::time::sleep(RETRY_INTERVAL - SECOND).await;
        assert_eq!(client.list_calls(), 1);

        tokio::time::sleep(2 * SECOND).await;
        assert_eq!(client.list_calls(), 2);
        assert_eq!(client.claims(), vec![vec![1]]);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn retry_after_a_failed_batch_precedes_the_interval() {
        let client = MockClient {
            failing_claim: Some(1),
            ..MockClient::with_listings([Some(vec![1]), Some(vec![1])])
        };
        let task = tokio::spawn(run(client.clone(), INTERVAL));

        tokio::time::sleep(RETRY_INTERVAL + SECOND).await;
        assert_eq!(client.claims(), vec![vec![1], vec![1]]);
        task.abort();
    }

    #[test]
    fn retry_delay_doubles_up_to_the_interval() {
        assert_eq!(retry_delay(1, INTERVAL), RETRY_INTERVAL);
        assert_eq!(retry_delay(2, INTERVAL), 2 * RETRY_INTERVAL);
        assert_eq!(retry_delay(3, INTERVAL), 4 * RETRY_INTERVAL);
        assert_eq!(retry_delay(8, INTERVAL), INTERVAL);
        assert_eq!(retry_delay(u32::MAX, INTERVAL), INTERVAL);
    }

    #[tokio::test(start_paused = true)]
    async fn consecutive_failures_wait_longer() {
        let client = MockClient::with_listings([None, None, Some(vec![1])]);
        let task = tokio::spawn(run(client.clone(), INTERVAL));

        tokio::time::sleep(RETRY_INTERVAL + SECOND).await;
        assert_eq!(client.list_calls(), 2);

        tokio::time::sleep(2 * RETRY_INTERVAL - 2 * SECOND).await;
        assert_eq!(client.list_calls(), 2);

        tokio::time::sleep(2 * SECOND).await;
        assert_eq!(client.list_calls(), 3);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn retry_does_not_wait_longer_than_a_short_interval() {
        let interval = Duration::from_secs(60);
        let client = MockClient::with_listings([None]);
        let task = tokio::spawn(run(client.clone(), interval));

        tokio::time::sleep(interval + SECOND).await;
        assert_eq!(client.list_calls(), 2);
        task.abort();
    }
}
