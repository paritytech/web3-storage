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
use std::future::Future;
use std::time::Duration;
use storage_primitives::BucketId;

/// Upper bound on the agreements of the provider in one
/// `claimable_agreements` page. The runtime clamps it to its
/// `MAX_CLAIMABLE_AGREEMENTS_PAGE`.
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
/// challenge response or a sync confirmation by at most one submission.
///
/// The chain rejects a claim with `AgreementNotFound` when the agreement is
/// already claimed, and the job logs it as a rejected claim. This happens in
/// two cases:
/// - any account can call `claim_expired_agreement`, and another submission
///   claimed between the page read and this submission;
/// - the client resubmits once after a lost transaction watch, and the first
///   submission was on the chain.
async fn claim_pass(chain_client: &SubxtChainClient) -> Result<(), ChainClientError> {
    claim_pages(
        |start_after| async move {
            tokio::time::timeout(READ_TIMEOUT, claimable_page(chain_client, start_after))
                .await
                .map_err(|_| {
                    ChainClientError::query(
                        "claimable agreements",
                        format!("timed out after {}s", READ_TIMEOUT.as_secs()),
                    )
                })?
        },
        |bucket_id| async move {
            let tx = storage_subxt::api::tx()
                .storage_provider()
                .claim_expired_agreement(bucket_id, subxt_account(&chain_client.account()));
            chain_client
                .submit_and_finalize(&tx, "claim_expired_agreement")
                .await
                .map(|_| ())
        },
    )
    .await
}

/// Read pages with `read_page`, starting with no cursor, and call `claim`
/// for every bucket in them, until a page returns no next cursor.
///
/// A claim that the chain rejects does not stop the pass, because the
/// rejection applies to one bucket. Every other error stops the pass,
/// because its cause also affects the following buckets: a claim that the
/// node did not submit, a claim that was not finalized in time, a lost
/// transaction watch, a failed chain read or a failed connection. A next
/// page that starts at the cursor of the current page also stops the pass:
/// the pages would repeat without an end.
async fn claim_pages<ReadPage, Page, Claim, Claimed>(
    mut read_page: ReadPage,
    mut claim: Claim,
) -> Result<(), ChainClientError>
where
    ReadPage: FnMut(Option<BucketId>) -> Page,
    Page: Future<Output = Result<(Vec<BucketId>, Option<BucketId>), ChainClientError>>,
    Claim: FnMut(BucketId) -> Claimed,
    Claimed: Future<Output = Result<(), ChainClientError>>,
{
    let mut start_after = None;
    loop {
        let (buckets, next) = read_page(start_after).await?;
        for bucket_id in buckets {
            match claim(bucket_id).await {
                Ok(()) => tracing::info!(bucket_id, "claimed expired agreement"),
                Err(e @ ChainClientError::TxRejected { .. }) => tracing::warn!(bucket_id, "{e}"),
                Err(e) => {
                    // The claim can be on the chain although the node has no
                    // result for it, so the log names the bucket.
                    tracing::warn!(bucket_id, "claim without a result, the pass ends");
                    return Err(e);
                }
            }
        }
        if next.is_none() {
            return Ok(());
        }
        if next == start_after {
            return Err(ChainClientError::query(
                "claimable agreements",
                "the next page starts at the cursor of the current page",
            ));
        }
        start_after = next;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    type Page = (Vec<BucketId>, Option<BucketId>);

    /// Run `claim_pages` over `pages`, keyed by cursor. `claim_error`
    /// returns the error of a bucket's claim, if any. Returns the result, the
    /// cursors read and the buckets that `claim` received.
    async fn run(
        pages: &[(Option<BucketId>, Page)],
        claim_error: impl Fn(BucketId) -> Option<ChainClientError>,
    ) -> (
        Result<(), ChainClientError>,
        Vec<Option<BucketId>>,
        Vec<BucketId>,
    ) {
        let cursors = RefCell::new(Vec::new());
        let claims = RefCell::new(Vec::new());
        let result = claim_pages(
            |start_after| {
                cursors.borrow_mut().push(start_after);
                let page = pages
                    .iter()
                    .find(|(cursor, _)| *cursor == start_after)
                    .map(|(_, page)| page.clone())
                    .ok_or_else(|| ChainClientError::query("claimable agreements", "no page"));
                async move { page }
            },
            |bucket_id| {
                claims.borrow_mut().push(bucket_id);
                let result = claim_error(bucket_id).map_or(Ok(()), Err);
                async move { result }
            },
        )
        .await;
        (result, cursors.into_inner(), claims.into_inner())
    }

    #[tokio::test]
    async fn a_pass_without_a_chain_connection_fails_on_the_first_read() {
        let (_chain_tx, chain_rx) = tokio::sync::watch::channel(None);
        let seed = sp_core::crypto::SecretString::new("//Alice".to_string());
        let account = provider_http::ProviderState::provider_account_from_seed(&seed)
            .expect("//Alice is a valid seed");
        let chain_client = SubxtChainClient::new(chain_rx, &seed, &account)
            .expect("//Alice signs as its own account");

        let result = claim_pass(&chain_client).await;

        assert!(matches!(
            result,
            Err(ChainClientError::Query {
                what: "chain connection",
                ..
            })
        ));
    }

    #[tokio::test]
    async fn every_page_is_read_and_a_rejected_claim_does_not_stop_the_pass() {
        let pages = [
            (None, (vec![1, 2], Some(2))),
            // An empty page before the last page.
            (Some(2), (vec![], Some(7))),
            (Some(7), (vec![9], None)),
        ];
        let (result, cursors, claims) = run(&pages, |bucket_id| match bucket_id {
            1 => Some(ChainClientError::tx_rejected(
                "claim_expired_agreement",
                "AgreementNotExpired",
            )),
            _ => None,
        })
        .await;

        assert!(result.is_ok());
        assert_eq!(cursors, vec![None, Some(2), Some(7)]);
        assert_eq!(claims, vec![1, 2, 9]);
    }

    #[tokio::test]
    async fn a_claim_without_a_result_stops_the_pass() {
        let pages = [(None, (vec![1, 2], Some(2))), (Some(2), (vec![3], None))];
        let (result, cursors, claims) = run(&pages, |bucket_id| {
            (bucket_id == 1).then(|| {
                ChainClientError::tx_submit("claim_expired_agreement", "not finalized within 120s")
            })
        })
        .await;

        assert!(matches!(result, Err(ChainClientError::TxSubmit { .. })));
        assert_eq!(cursors, vec![None]);
        assert_eq!(claims, vec![1]);
    }

    #[tokio::test]
    async fn a_claim_that_fails_on_the_connection_stops_the_pass() {
        let pages = [(None, (vec![1, 2], Some(2))), (Some(2), (vec![3], None))];
        let (result, cursors, claims) = run(&pages, |bucket_id| {
            (bucket_id == 1).then(|| ChainClientError::query("chain connection", "closed"))
        })
        .await;

        assert!(matches!(result, Err(ChainClientError::Query { .. })));
        assert_eq!(cursors, vec![None]);
        assert_eq!(claims, vec![1]);
    }

    #[tokio::test]
    async fn a_failed_read_stops_the_pass() {
        let pages = [(None, (vec![1], Some(1)))];
        let (result, cursors, claims) = run(&pages, |_| None).await;

        assert!(matches!(result, Err(ChainClientError::Query { .. })));
        assert_eq!(cursors, vec![None, Some(1)]);
        assert_eq!(claims, vec![1]);
    }

    #[tokio::test]
    async fn a_cursor_that_does_not_advance_stops_the_pass() {
        let pages = [(None, (vec![1], Some(5))), (Some(5), (vec![2], Some(5)))];
        let (result, cursors, claims) = run(&pages, |_| None).await;

        assert!(matches!(result, Err(ChainClientError::Query { .. })));
        assert_eq!(cursors, vec![None, Some(5)]);
        assert_eq!(claims, vec![1, 2]);
    }
}
