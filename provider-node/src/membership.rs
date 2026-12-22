// SPDX-License-Identifier: GPL-3.0-only

//! Chain-backed [`MembershipResolver`] and [`MembershipInvalidations`].

use crate::chain_connection::{self, ChainWatch};
use provider_auth::{
    AgreementRole, BucketAccess, Invalidation, LocalBucketAgreement, Member, MembershipError,
    MembershipInvalidations, MembershipResolver,
};
use provider_events::{BlockEvent, BlockEventRx};
use sp_core::crypto::AccountId32;
use std::sync::atomic::{AtomicBool, Ordering};
use storage_primitives::{BucketId, Role};
use storage_subxt::api::runtime_types::pallet_storage_provider::types::ProviderRole;
use storage_subxt::bucket_members::{
    read_member_pages, MemberPagesError, BUCKET_MEMBERS_PAGE_LIMIT,
};
use subxt::{OnlineClient, PolkadotConfig};
use tokio::sync::broadcast::error::TryRecvError;

/// Membership resolver over the node's shared chain connection, so lookups
/// follow reconnects instead of pinning their own socket.
pub struct ChainMembershipResolver {
    chain_rx: ChainWatch,
    /// `provider_id` parsed to an account, for resolving this node's own
    /// agreement on a bucket (replicas serve reads to everyone, and the
    /// agreement's quota bounds uploads). A provider id that is not an SS58
    /// account (the chainless dev placeholder) makes every bucket resolve as
    /// having no agreement.
    provider_account: Option<AccountId32>,
}

impl ChainMembershipResolver {
    pub fn new(chain_rx: ChainWatch, provider_account: Option<AccountId32>) -> Self {
        Self {
            chain_rx,
            provider_account,
        }
    }

    /// Resolved per lookup so reconnects are picked up.
    fn api(&self) -> Result<OnlineClient<PolkadotConfig>, MembershipError> {
        chain_connection::current_api(&self.chain_rx)
            .map_err(|e| MembershipError::Unavailable(e.to_string()))
    }
}

#[async_trait::async_trait]
impl MembershipResolver for ChainMembershipResolver {
    async fn fetch_access(&self, bucket_id: BucketId) -> Result<BucketAccess, MembershipError> {
        let api = self.api()?;

        // `unvalidated`: see the `storage-subxt` crate docs.
        let storage_address = storage_subxt::api::storage()
            .storage_provider()
            .buckets()
            .unvalidated();

        let at = api
            .at_current_block()
            .await
            .map_err(|e| MembershipError::Unavailable(e.to_string()))?;
        let result = at
            .storage()
            .try_fetch(storage_address, (bucket_id,))
            .await
            .map_err(|e| MembershipError::Unavailable(e.to_string()))?;

        // No such bucket: memberless and member-only, so nobody gets in.
        // Distinct from a bucket we cannot decode, below.
        let Some(bucket_value) = result else {
            return Ok(BucketAccess::private(Vec::new()));
        };

        let bucket = bucket_value.decode().map_err(|e| MembershipError::Decode {
            bucket_id,
            reason: e.to_string(),
        })?;

        let members = fetch_members(&at, bucket_id, bucket.member_count).await?;

        // `create_bucket` seeds an admin and `remove_member` refuses to drop the
        // last one, so zero members means something changed chain-side. The
        // caller reads it as "not a member".
        if members.is_empty() {
            tracing::warn!(bucket_id, "auth: bucket decoded with zero members");
        } else {
            tracing::debug!(bucket_id, count = members.len(), "auth: resolved members");
        }

        // Existence of the agreement is the proxy - expiry is not re-checked
        // here, so a lapsed-but-unpruned agreement keeps serving until the
        // entry is invalidated or falls out of the TTL, the same freshness
        // bound the member set lives under.
        let local_agreement = match &self.provider_account {
            Some(own) => {
                let agreement_address = storage_subxt::api::storage()
                    .storage_provider()
                    .storage_agreements()
                    .unvalidated();
                let result = at
                    .storage()
                    .try_fetch(
                        agreement_address,
                        (bucket_id, crate::runtime_conversions::subxt_account(own)),
                    )
                    .await
                    .map_err(|e| MembershipError::Unavailable(e.to_string()))?;
                match result {
                    Some(agreement_value) => {
                        let agreement =
                            agreement_value
                                .decode()
                                .map_err(|e| MembershipError::Decode {
                                    bucket_id,
                                    reason: e.to_string(),
                                })?;
                        Some(LocalBucketAgreement {
                            role: agreement_role(&agreement.role),
                            agreement_id: agreement.agreement_id.into(),
                            max_bytes: agreement.max_bytes,
                            expires_at: agreement.expires_at,
                        })
                    }
                    None => None,
                }
            }
            None => None,
        };

        Ok(BucketAccess {
            members,
            visibility: bucket.visibility.into(),
            local_agreement,
        })
    }
}

/// Members of `bucket_id` at `at`. `member_count` must be `Bucket::member_count`
/// at the same block.
async fn fetch_members<C>(
    at: &subxt::client::ClientAtBlock<PolkadotConfig, C>,
    bucket_id: BucketId,
    member_count: u32,
) -> Result<Vec<Member>, MembershipError>
where
    C: subxt::client::OnlineClientAtBlockT<PolkadotConfig>,
{
    let pages = read_member_pages(bucket_id, member_count, |start_after| async move {
        let payload = storage_subxt::api::runtime_apis()
            .storage_provider_api()
            .bucket_members(bucket_id, start_after, BUCKET_MEMBERS_PAGE_LIMIT)
            .unvalidated();
        at.runtime_apis().call(payload).await
    })
    .await;
    members_from_pages(bucket_id, pages)
}

/// Converts the result of [`read_member_pages`] to the resolver's types.
fn members_from_pages<R: Into<Role>, E: std::fmt::Display>(
    bucket_id: BucketId,
    pages: Result<Vec<(subxt::utils::AccountId32, R)>, MemberPagesError<E>>,
) -> Result<Vec<Member>, MembershipError> {
    let members = pages.map_err(|e| {
        MembershipError::Unavailable(match e {
            MemberPagesError::Read(e) => e.to_string(),
            MemberPagesError::RepeatedPage => {
                format!("bucket_members repeated a page for bucket {bucket_id}")
            }
        })
    })?;
    Ok(members
        .into_iter()
        .map(|(account, role)| (AccountId32::new(account.0), role.into()).into())
        .collect())
}

/// [`MembershipInvalidations`] over the chain-state coordinator's per-block
/// fan-out.
///
/// `Mutex` rather than requiring `&mut self`, because the cache drains
/// through a shared reference; `try_recv` is synchronous, so no guard is ever
/// held across an `.await`.
pub struct BlockEventInvalidations {
    events: parking_lot::Mutex<BlockEventRx>,
    /// Set once a closed feed has been logged, so a dead follower doesn't
    /// spam a warning on every subsequent authenticated request.
    closed_warned: AtomicBool,
}

impl BlockEventInvalidations {
    pub fn new(events: BlockEventRx) -> Self {
        Self {
            events: parking_lot::Mutex::new(events),
            closed_warned: AtomicBool::new(false),
        }
    }
}

impl MembershipInvalidations for BlockEventInvalidations {
    fn drain(&self) -> Invalidation {
        let mut events = self.events.lock();
        let mut buckets = Vec::new();
        let mut all = false;
        loop {
            match events.try_recv() {
                Ok(BlockEvent::BucketMembershipChanged { bucket_id }) if !all => {
                    buckets.push(bucket_id)
                }
                // A new replica agreement changes the cached agreement of the
                // bucket, whoever the replica is (cheaper to drop the entry
                // than to check whether it is us).
                Ok(BlockEvent::ReplicaAgreementEstablished { bucket_id, .. }) if !all => {
                    buckets.push(bucket_id)
                }
                // The follower re-read chain state wholesale, or this task
                // fell behind the fan-out — either way, events before this
                // point were missed for good. Keep draining rather than
                // returning here, so the backlog actually clears instead of
                // leaving the feed permanently lagged.
                Ok(BlockEvent::Resubscribed { .. }) => all = true,
                // A membership event's bucket id could not be attributed to
                // a specific bucket (decode failure or a dropped block) - the
                // same "trust nothing cached" reaction as Resubscribed, but
                // it does not imply anything about the other event kinds.
                Ok(BlockEvent::MembershipScopeUnknown { .. }) => all = true,
                Ok(_) => {}
                Err(TryRecvError::Lagged(_)) => all = true,
                Err(TryRecvError::Empty) => break,
                // The follower is gone. Degrade to TTL-only expiry rather than
                // failing authorization closed — a dead follower must not
                // take the node's auth path down with it.
                Err(TryRecvError::Closed) => {
                    if !self.closed_warned.swap(true, Ordering::Relaxed) {
                        tracing::warn!(
                            "membership invalidation feed closed; falling back to TTL-only expiry"
                        );
                    }
                    break;
                }
            }
        }
        // Released before logging, so the lock covers only the receive loop.
        drop(events);
        if all {
            tracing::info!("membership feed: every bucket changed or was missed");
            Invalidation::All
        } else if buckets.is_empty() {
            Invalidation::None
        } else {
            tracing::debug!(?buckets, "membership feed: drained bucket changes");
            Invalidation::Buckets(buckets)
        }
    }
}

/// The role of an on-chain agreement, without the replica sync terms.
fn agreement_role(role: &ProviderRole<u128, u32>) -> AgreementRole {
    match role {
        ProviderRole::Primary => AgreementRole::Primary,
        ProviderRole::Replica { .. } => AgreementRole::Replica,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agreement_role_maps_both_variants() {
        assert_eq!(
            agreement_role(&ProviderRole::Primary),
            AgreementRole::Primary
        );
        assert_eq!(
            agreement_role(&ProviderRole::Replica {
                sync_balance: 700,
                sync_price: 25,
                min_sync_interval: 600,
                last_sync: None,
            }),
            AgreementRole::Replica
        );
    }

    #[test]
    fn members_from_pages_converts_members_and_errors() {
        type Pages = Result<Vec<(subxt::utils::AccountId32, Role)>, MemberPagesError<&'static str>>;

        let pages: Pages = Ok(vec![(subxt::utils::AccountId32([4; 32]), Role::Writer)]);
        assert_eq!(
            members_from_pages(1, pages).unwrap(),
            [(AccountId32::new([4; 32]), Role::Writer).into()]
        );

        let pages: Pages = Err(MemberPagesError::Read("chain down"));
        assert!(matches!(
            members_from_pages(1, pages),
            Err(MembershipError::Unavailable(e)) if e == "chain down"
        ));

        let pages: Pages = Err(MemberPagesError::RepeatedPage);
        assert!(matches!(
            members_from_pages(7, pages),
            Err(MembershipError::Unavailable(e)) if e == "bucket_members repeated a page for bucket 7"
        ));
    }

    #[tokio::test]
    async fn chain_resolver_fails_cleanly_before_first_connect() {
        // Before the chain-state coordinator publishes a connection, auth
        // lookups must surface a retryable error rather than panic or hang.
        let (_tx, rx) = tokio::sync::watch::channel(None);
        let resolver = ChainMembershipResolver::new(rx, None);
        let err = resolver
            .fetch_access(1)
            .await
            .expect_err("no connection published yet");
        // Retryable, not a decode bug — the node maps this onto a 503.
        assert!(
            matches!(err, MembershipError::Unavailable(_)),
            "unexpected error: {err}"
        );
    }

    // ── BlockEventInvalidations ─────────────────────────────────────────────

    use tokio::sync::broadcast;

    #[test]
    fn a_replica_agreement_invalidates_its_bucket() {
        // The node's agreement is resolved into the bucket's cached entry, so a
        // new replica agreement must drop it like a member change does.
        let (tx, rx) = broadcast::channel(4);
        let _ = tx.send(BlockEvent::ReplicaAgreementEstablished {
            bucket_id: 5,
            provider: AccountId32::new([1u8; 32]),
        });

        let feed = BlockEventInvalidations::new(rx);
        assert_eq!(feed.drain(), Invalidation::Buckets(vec![5]));
    }

    #[test]
    fn a_lagged_feed_invalidates_everything() {
        // Overflow the small buffer without ever draining, so the receiver's
        // first read comes back `Lagged` rather than `Ok`.
        let (tx, rx) = broadcast::channel(2);
        for bucket_id in 0..5 {
            let _ = tx.send(BlockEvent::BucketMembershipChanged { bucket_id });
        }

        let feed = BlockEventInvalidations::new(rx);
        assert_eq!(feed.drain(), Invalidation::All);
    }

    #[test]
    fn drain_clears_the_backlog_past_a_lag() {
        let (tx, rx) = broadcast::channel(2);
        for bucket_id in 0..5 {
            let _ = tx.send(BlockEvent::BucketMembershipChanged { bucket_id });
        }
        let feed = BlockEventInvalidations::new(rx);
        assert_eq!(feed.drain(), Invalidation::All);

        // The first drain must have consumed the messages still buffered past
        // the lag, not just flagged `All` and left them queued — otherwise a
        // second drain with nothing new sent would still find them.
        assert_eq!(feed.drain(), Invalidation::None);
    }

    #[test]
    fn a_closed_feed_degrades_to_ttl_only() {
        let (tx, rx) = broadcast::channel::<BlockEvent>(4);
        drop(tx);

        // A dead follower must not fail authorization closed: the feed simply
        // has nothing more to report, leaving the TTL as the only bound.
        let feed = BlockEventInvalidations::new(rx);
        assert_eq!(feed.drain(), Invalidation::None);
    }
}
