// SPDX-License-Identifier: Apache-2.0

//! The providers a client reads a bucket's data from, and their order.
//!
//! The chain records what each provider acknowledged: a primary that signed
//! the current snapshot, a replica that confirmed a sync to it. Those
//! providers are liable for that state ("Liability" and "Replica providers"
//! under Multi-Provider Coordination in
//! `docs/design/scalable-web3-storage-implementation.md`), so reads query them
//! first and the bucket's other providers after them. The other primaries can
//! contain data appended after the last checkpoint.

use crate::base::ClientError;
use crate::convert;
use crate::substrate::{
    fetch_bucket, fetch_bucket_agreements, parse_multiaddr_to_http, SubstrateClient,
};
use storage_primitives::BucketId;
use storage_subxt::api;
use storage_subxt::api::runtime_types::pallet_storage_provider::types::ProviderRole;

/// A provider of a bucket and what the chain records about its copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReadProvider {
    /// HTTP(S) base URL of the provider node.
    pub url: String,
    /// Primary agreement (`true`) or replica agreement (`false`).
    pub primary: bool,
    /// The provider signed the bucket's current snapshot (primary) or
    /// confirmed a sync to it (replica).
    pub acknowledged_snapshot: bool,
}

/// Provider URLs in the order a read queries them:
///
/// 1. primaries that signed the current snapshot;
/// 2. replicas that confirmed a sync to the current snapshot;
/// 3. the other primaries, which can contain data appended after the last
///    checkpoint;
/// 4. the other replicas.
///
/// Providers of one group keep their order. A URL appears once.
pub(crate) fn read_order(mut providers: Vec<ReadProvider>) -> Vec<String> {
    let group = |p: &ReadProvider| match (p.acknowledged_snapshot, p.primary) {
        (true, true) => 0,
        (true, false) => 1,
        (false, true) => 2,
        (false, false) => 3,
    };
    providers.sort_by_key(group);
    let mut urls: Vec<String> = Vec::with_capacity(providers.len());
    for provider in providers {
        if !urls.contains(&provider.url) {
            urls.push(provider.url);
        }
    }
    urls
}

/// Read the bucket's providers from chain and return their URLs in read order
/// (see [`read_order`]). The list omits a provider whose account or
/// registration is missing or does not decode, and one whose multiaddr is not
/// an HTTP(S) endpoint.
pub(crate) async fn resolve_read_providers(
    chain: &SubstrateClient,
    bucket_id: BucketId,
) -> Result<Vec<String>, ClientError> {
    let at = chain.at_current_block().await?;

    let (bucket, agreements) = futures::try_join!(
        fetch_bucket(&at, bucket_id),
        fetch_bucket_agreements(&at, bucket_id),
    )?;
    let bucket =
        bucket.ok_or_else(|| ClientError::Chain(format!("Bucket {bucket_id} not found")))?;
    let snapshot = bucket.snapshot;
    let signers: Vec<bool> = snapshot
        .as_ref()
        .map(|s| s.primary_signers.as_bits().iter().collect())
        .unwrap_or_default();

    // (account, primary, acknowledged the current snapshot)
    let mut accounts: Vec<(subxt::utils::AccountId32, bool, bool)> =
        convert::unbounded(bucket.primary_providers)
            .into_iter()
            .enumerate()
            .map(|(index, account)| (account, true, signers.get(index).copied().unwrap_or(false)))
            .collect();
    for agreement in agreements {
        let ProviderRole::Replica { last_sync, .. } = agreement.role else {
            continue;
        };
        let Some(account) = convert::account_from_runtime_api(&agreement.provider, "provider")
        else {
            continue;
        };
        let synced = match (&last_sync, &snapshot) {
            (Some(sync), Some(snapshot)) => sync.commitment == snapshot.commitment,
            _ => false,
        };
        accounts.push((account, false, synced));
    }

    let entry = at
        .storage()
        .entry(api::storage().storage_provider().providers())
        .map_err(|e| ClientError::Chain(format!("Failed to prepare provider query: {e}")))?;
    // One fetch per account, run concurrently; an account listed twice (as
    // primary and replica) is fetched once.
    let mut unique: Vec<subxt::utils::AccountId32> = Vec::with_capacity(accounts.len());
    for (account, _, _) in &accounts {
        if !unique.contains(account) {
            unique.push(*account);
        }
    }
    let registrations =
        futures::future::try_join_all(unique.iter().map(|account| entry.try_fetch((*account,))))
            .await
            .map_err(|e| ClientError::Chain(format!("Failed to read provider: {e}")))?;
    let urls: Vec<(subxt::utils::AccountId32, String)> = unique
        .into_iter()
        .zip(registrations)
        .filter_map(|(account, value)| {
            let Ok(registration) = value?.decode() else {
                tracing::warn!("Failed to decode provider {account}");
                return None;
            };
            match parse_multiaddr_to_http(&convert::unbounded(registration.multiaddr)) {
                Ok(url) => Some((account, url)),
                Err(e) => {
                    tracing::warn!("Provider {account} has an unusable multiaddr: {e}");
                    None
                }
            }
        })
        .collect();

    let providers = accounts
        .into_iter()
        .filter_map(|(account, primary, acknowledged_snapshot)| {
            let (_, url) = urls.iter().find(|(a, _)| *a == account)?;
            Some(ReadProvider {
                url: url.clone(),
                primary,
                acknowledged_snapshot,
            })
        })
        .collect();
    Ok(read_order(providers))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(url: &str, primary: bool, acknowledged_snapshot: bool) -> ReadProvider {
        ReadProvider {
            url: url.to_string(),
            primary,
            acknowledged_snapshot,
        }
    }

    #[test]
    fn providers_that_acknowledged_the_snapshot_are_first() {
        let urls = read_order(vec![
            provider("primary-unsigned", true, false),
            provider("replica-behind", false, false),
            provider("replica-synced", false, true),
            provider("primary-signed", true, true),
        ]);
        assert_eq!(
            urls,
            [
                "primary-signed",
                "replica-synced",
                "primary-unsigned",
                "replica-behind"
            ]
        );
    }

    #[test]
    fn providers_of_one_group_keep_their_order() {
        let urls = read_order(vec![
            provider("b", true, true),
            provider("a", true, true),
            provider("c", true, false),
        ]);
        assert_eq!(urls, ["b", "a", "c"]);
    }

    #[test]
    fn a_url_appears_once() {
        let urls = read_order(vec![
            provider("a", false, false),
            provider("a", true, true),
            provider("b", true, false),
        ]);
        assert_eq!(urls, ["a", "b"]);
    }
}
