// SPDX-License-Identifier: GPL-3.0-only

//! Periodic claim of this provider's agreements past the settlement window.
//!
//! One pass reads the provider's agreements, selects those past
//! `expires_at + SettlementTimeout`, and submits one `claim_expired_agreement`
//! transaction for each. The first pass runs at start. A claim has no
//! deadline: a later pass claims what one pass does not.

use crate::runtime_conversions::{claimable_buckets, subxt_account};
use crate::subxt_client::{fetch_current_anchor_block, SubxtChainClient};
use provider_types::ChainClientError;
use std::time::Duration;
use storage_primitives::BucketId;

/// Upper bound on the read of the claimable agreements, so that a read
/// without an answer does not stop the job. The read is a runtime API call
/// that iterates every agreement on the chain.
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

/// Claim every agreement of this provider past the settlement window, one
/// transaction per agreement.
///
/// The client submits one transaction at a time, so one claim delays a
/// challenge response or a sync confirmation by at most one submission. A
/// claim that the chain rejects or that the node cannot submit does not stop
/// the pass. A failed chain read does, because the connection is lost.
///
/// The client resubmits once after a lost transaction watch. If the first
/// submission was on the chain, the chain rejects the second one with
/// `AgreementNotFound`: the agreement is claimed.
async fn claim_pass(chain_client: &SubxtChainClient) -> Result<(), ChainClientError> {
    let buckets = tokio::time::timeout(READ_TIMEOUT, buckets_to_claim(chain_client))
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
            Err(ChainClientError::TxRejected { reason, .. })
                if reason.contains("AgreementNotFound") =>
            {
                tracing::info!(bucket_id, "expired agreement is already claimed")
            }
            Err(e @ (ChainClientError::TxRejected { .. } | ChainClientError::TxSubmit { .. })) => {
                tracing::warn!(bucket_id, "{e}")
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// The buckets with an agreement of this provider past the settlement window.
async fn buckets_to_claim(
    chain_client: &SubxtChainClient,
) -> Result<Vec<BucketId>, ChainClientError> {
    let at = chain_client.at_current_block().await?;
    let agreements = at
        .runtime_apis()
        .call(
            storage_subxt::api::runtime_apis()
                .storage_provider_api()
                .provider_agreements(subxt_account(&chain_client.account()))
                .unvalidated(),
        )
        .await
        .map_err(|e| ChainClientError::query("provider agreements", e))?;
    let now = fetch_current_anchor_block(&at).await?;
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
