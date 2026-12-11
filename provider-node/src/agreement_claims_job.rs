// SPDX-License-Identifier: GPL-3.0-only

//! Periodic claim of this provider's agreements past the settlement window.
//!
//! One pass reads the provider's agreements, selects those past
//! `expires_at + SettlementTimeout`, and submits `claim_expired_agreement`
//! for them in `force_batch` transactions. The first pass runs at start.

use crate::runtime_conversions::{claim_batch, claimable_buckets, failed_claims, subxt_account};
use crate::subxt_client::{
    fetch_current_anchor_block, provider_agreements, BlockClient, SubxtChainClient,
};
use provider_types::ChainClientError;
use std::time::Duration;
use storage_primitives::BucketId;

/// Delay before the next pass after a failed pass, when the interval is
/// longer.
const RETRY_INTERVAL: Duration = Duration::from_secs(600);

/// Upper bound on the read of the claimable agreements. The read is a
/// runtime API call that iterates every agreement on the chain.
const READ_TIMEOUT: Duration = Duration::from_secs(120);

/// Maximum number of claims in one batch.
///
/// A rough estimate from the benchmarked weights, not a measurement: one
/// `claim_expired_agreement` costs about 1 ms of ref time and 6 KB of proof
/// size, and a block accepts about 1.5 s and 7.5 MiB of normal transactions,
/// so about 1,200 claims fit in one transaction. 16 claims use about 1% of a
/// block. A larger backlog takes more batches.
const MAX_CLAIMS_PER_BATCH: usize = 16;

/// Start the job: one pass now, then one pass every `interval`. After a
/// failed pass the next pass starts after at most [`RETRY_INTERVAL`].
pub(crate) fn start(chain_client: SubxtChainClient, interval: Duration) {
    tracing::info!(
        "Expired agreement claims started, one pass every {}s",
        interval.as_secs()
    );
    tokio::spawn(async move {
        loop {
            let delay = match claim_pass(&chain_client).await {
                Ok(()) => interval,
                Err(e) => {
                    let delay = interval.min(RETRY_INTERVAL);
                    tracing::warn!(
                        "claiming expired agreements failed, next attempt in {}s: {e}",
                        delay.as_secs()
                    );
                    delay
                }
            };
            tokio::time::sleep(delay).await;
        }
    });
}

/// Claim every agreement of this provider past the settlement window, in
/// batches of at most [`MAX_CLAIMS_PER_BATCH`] claims.
///
/// Returns the error of the first batch that fails; the next pass lists the
/// agreements again. Each batch takes the submission lock of the client on
/// its own, so a challenge response or a sync confirmation waits for at most
/// one batch.
async fn claim_pass(chain_client: &SubxtChainClient) -> Result<(), ChainClientError> {
    let (at, claims) = tokio::time::timeout(READ_TIMEOUT, async {
        let at = chain_client.at_current_block().await?;
        let claims = buckets_to_claim(chain_client, &at).await?;
        Ok::<_, ChainClientError>((at, claims))
    })
    .await
    .map_err(|_| {
        ChainClientError::query(
            "claimable agreements",
            format!("timed out after {}s", READ_TIMEOUT.as_secs()),
        )
    })??;
    if claims.is_empty() {
        return Ok(());
    }
    tracing::info!(count = claims.len(), "claiming expired agreements");
    for batch in claims.chunks(MAX_CLAIMS_PER_BATCH) {
        submit_claims(chain_client, &at, batch).await?;
    }
    Ok(())
}

/// The buckets with an agreement of this provider past the settlement window.
async fn buckets_to_claim(
    chain_client: &SubxtChainClient,
    at: &BlockClient,
) -> Result<Vec<BucketId>, ChainClientError> {
    let (agreements, now) = tokio::try_join!(
        provider_agreements(at, subxt_account(&chain_client.account())),
        fetch_current_anchor_block(at)
    )?;
    let settlement_timeout = at
        .constants()
        .entry(
            storage_subxt::api::constants()
                .storage_provider()
                .settlement_timeout()
                .unvalidated(),
        )
        .map_err(|e| ChainClientError::decode("SettlementTimeout", e))?;
    Ok(claimable_buckets(agreements, now, settlement_timeout))
}

/// Submit one `force_batch` of claims and log each claim that the chain
/// rejects, for example for an open challenge.
async fn submit_claims(
    chain_client: &SubxtChainClient,
    at: &BlockClient,
    batch: &[BucketId],
) -> Result<(), ChainClientError> {
    const WHAT: &str = "claim_expired_agreement batch";

    let tx = claim_batch(at, batch).map_err(|e| ChainClientError::tx_submit(WHAT, e))?;
    let inclusion = chain_client.submit_and_finalize(&tx, WHAT).await?;
    // `force_batch` succeeds even when items fail, so this lists attempts.
    tracing::info!(?batch, "attempted expired agreement claims");
    let Some(inclusion) = inclusion else {
        return Ok(());
    };
    match failed_claims(batch, inclusion.events.iter(), &at.metadata()) {
        Ok(failures) => {
            for (bucket_id, error) in failures {
                tracing::warn!(bucket_id, "expired agreement claim failed: {error}");
            }
        }
        Err(e) => tracing::warn!(?batch, "{e}"),
    }
    Ok(())
}
