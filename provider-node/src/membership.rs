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
use storage_primitives::BucketId;
use storage_subxt::api::runtime_types::pallet_storage_provider::types::ProviderRole;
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

        let Some(bucket_value) = result else {
            return Ok(BucketAccess::private(Vec::new()));
        };

        let bucket = bucket_value.decode().map_err(|e| MembershipError::Decode {
            bucket_id,
            reason: e.to_string(),
        })?;

        let members = fetch_members(&at, bucket_id).await?;

        if members.is_empty() {
            tracing::warn!(bucket_id, "auth: bucket decoded with zero members");
        } else {
            tracing::debug!(bucket_id, count = members.len(), "auth: resolved members");
        }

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

/// Largest page the `bucket_members` runtime API returns.
const MEMBERS_PAGE_LIMIT: u32 = 256;

async fn fetch_members<C>(
    at: &subxt::client::ClientAtBlock<PolkadotConfig, C>,
    bucket_id: BucketId,
) -> Result<Vec<Member>, MembershipError>
where
    C: subxt::client::OnlineClientAtBlockT<PolkadotConfig>,
{
    let mut members = Vec::new();
    let mut start_after = None;
    loop {
        let payload = storage_subxt::api::runtime_apis()
            .storage_provider_api()
            .bucket_members(bucket_id, start_after.take(), MEMBERS_PAGE_LIMIT)
            .unvalidated();
        let page = at
            .runtime_apis()
            .call(payload)
            .await
            .map_err(|e| MembershipError::Unavailable(e.to_string()))?;
        let full = page.len() >= MEMBERS_PAGE_LIMIT as usize;
        start_after = page.last().map(|(account, _)| *account);
        members.extend(
            page.into_iter()
                .map(|(account, role)| (AccountId32::new(account.0), role.into()).into()),
        );
        if !full {
            return Ok(members);
        }
    }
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
                Ok(BlockEvent::ReplicaAgreementEstablished { bucket_id, .. }) if !all => {
                    buckets.push(bucket_id)
                }
                Ok(BlockEvent::Resubscribed { .. }) => all = true,
                Ok(BlockEvent::MembershipScopeUnknown { .. }) => all = true,
                Ok(_) => {}
                Err(TryRecvError::Lagged(_)) => all = true,
                Err(TryRecvError::Empty) => break,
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

    #[tokio::test]
    async fn chain_resolver_fails_cleanly_before_first_connect() {
        let (_tx, rx) = tokio::sync::watch::channel(None);
        let resolver = ChainMembershipResolver::new(rx, None);
        let err = resolver
            .fetch_access(1)
            .await
            .expect_err("no connection published yet");
        assert!(
            matches!(err, MembershipError::Unavailable(_)),
            "unexpected error: {err}"
        );
    }

    use tokio::sync::broadcast;

    #[test]
    fn a_replica_agreement_invalidates_its_bucket() {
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

        assert_eq!(feed.drain(), Invalidation::None);
    }

    #[test]
    fn a_closed_feed_degrades_to_ttl_only() {
        let (tx, rx) = broadcast::channel::<BlockEvent>(4);
        drop(tx);

        let feed = BlockEventInvalidations::new(rx);
        assert_eq!(feed.drain(), Invalidation::None);
    }
}
