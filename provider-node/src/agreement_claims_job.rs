// SPDX-License-Identifier: GPL-3.0-only

//! Periodic claim of this provider's agreements past the settlement window.
//!
//! One pass reads the claimable agreements of the provider from the
//! `claimable_agreements` runtime API and submits one
//! `claim_expired_agreement` transaction for each. The first pass runs at
//! start. A claim has no deadline: a later pass claims what one pass does not.

use crate::runtime_conversions::subxt_account;
use crate::subxt_client::SubxtChainClient;
use provider_types::ChainClientError;
use std::time::Duration;
use storage_primitives::BucketId;

/// Agreements that one `claimable_agreements` call reads.
const PAGE_SIZE: u32 = 256;

/// Upper bound on the read of one page, so that a read without an answer
/// does not stop the job.
const READ_TIMEOUT: Duration = Duration::from_secs(120);

/// Start the job: one pass now, then one pass `interval` after the end of
/// the previous pass.
pub(crate) fn start(chain_client: SubxtChainClient, interval: Duration) {
    tracing::info!(
        "Expired agreement claims started, one pass every {}s",
        interval.as_secs()
    );
    tokio::spawn(async move {
        loop {
            if let Err(e) = claim_pass(&chain_client).await {
                tracing::warn!("claiming expired agreements failed: {e}");
            }
            tokio::time::sleep(interval).await;
        }
    });
}

/// Claim every agreement of this provider that the chain lists as claimable,
/// page by page, one transaction per agreement.
///
/// The client submits one transaction at a time, so one claim delays a
/// challenge response or a sync confirmation by at most one submission. A
/// claim that the chain rejects or that the node cannot submit does not stop
/// the pass. A failed chain read does, because the connection is lost.
///
/// The client resubmits once after a lost transaction watch. If the first
/// submission was on the chain, the chain rejects the second one with
/// `AgreementNotFound` and the job logs it as a rejected claim, although the
/// agreement is claimed.
async fn claim_pass(chain_client: &SubxtChainClient) -> Result<(), ChainClientError> {
    let mut start_after = None;
    loop {
        let (buckets, next) =
            tokio::time::timeout(READ_TIMEOUT, claimable_page(chain_client, start_after))
                .await
                .map_err(|_| {
                    ChainClientError::query(
                        "claimable agreements",
                        format!("timed out after {}s", READ_TIMEOUT.as_secs()),
                    )
                })??;
        for bucket_id in buckets {
            let tx = storage_subxt::api::tx()
                .storage_provider()
                .claim_expired_agreement(bucket_id);
            match chain_client
                .submit_and_finalize(&tx, "claim_expired_agreement")
                .await
            {
                Ok(_) => tracing::info!(bucket_id, "claimed expired agreement"),
                Err(
                    e @ (ChainClientError::TxRejected { .. } | ChainClientError::TxSubmit { .. }),
                ) => {
                    tracing::warn!(bucket_id, "{e}")
                }
                Err(e) => return Err(e),
            }
        }
        match next {
            Some(bucket_id) => start_after = Some(bucket_id),
            None => return Ok(()),
        }
    }
}

/// One page of the buckets whose agreement this provider can claim now, and
/// the `start_after` of the next page. The runtime applies the rule of
/// `claim_expired_agreement`.
async fn claimable_page(
    chain_client: &SubxtChainClient,
    start_after: Option<BucketId>,
) -> Result<(Vec<BucketId>, Option<BucketId>), ChainClientError> {
    chain_client
        .at_current_block()
        .await?
        .runtime_apis()
        .call(
            storage_subxt::api::runtime_apis()
                .storage_provider_api()
                .claimable_agreements(
                    subxt_account(&chain_client.account()),
                    start_after,
                    PAGE_SIZE,
                )
                .unvalidated(),
        )
        .await
        .map_err(|e| ChainClientError::query("claimable agreements", e))
}
