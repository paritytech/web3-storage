// SPDX-License-Identifier: GPL-3.0-only

//! Decoding a finalized block's raw events into [`BlockEvent`]s for the
//! coordinators.
//!
//! Events decode through the static `storage-subxt` bindings, so a runtime
//! change that reshapes one of these events surfaces as a decode failure
//! instead of silently yielding `None` on dynamic field lookups. See
//! [`decode_block_events`] for how each kind of failure is handled.

use provider_events::BlockEvent;
use sp_runtime::AccountId32;
use storage_subxt::api::{
    storage_provider::{events as pallet_events, Event as StorageProviderEvent},
    system::events as system_events,
    Event,
};
use subxt::{events::Event as RawEvent, PolkadotConfig};

/// Whether `event` is a storage-provider event that changes a bucket's member
/// set or agreements. A decode failure of one of these escalates instead of being dropped;
/// see [`escalate_membership_decode_failure`].
fn is_membership_event(event: &RawEvent<'_, PolkadotConfig>) -> bool {
    event.is::<pallet_events::BucketCreated>()
        || event.is::<pallet_events::MemberSet>()
        || event.is::<pallet_events::MemberRemoved>()
        || event.is::<pallet_events::BucketDeleted>()
        || event.is::<pallet_events::BucketVisibilityChanged>()
        || event.is::<pallet_events::SlashedProviderRemoved>()
        || event.is::<pallet_events::StorageAgreementEstablished>()
        || event.is::<pallet_events::AgreementToppedUp>()
        || event.is::<pallet_events::AgreementEnded>()
        || event.is::<pallet_events::AgreementExtended>()
}

/// Whether `event` is a storage-provider event that maps to a [`BlockEvent`]
/// other than a membership change.
pub(crate) fn is_other_relevant_event(event: &RawEvent<'_, PolkadotConfig>) -> bool {
    event.is::<pallet_events::ChallengeCreated>()
        || event.is::<pallet_events::ReplicaAgreementEstablished>()
        || event.is::<pallet_events::BucketCheckpointed>()
        || event.is::<pallet_events::ProviderRegistered>()
        || event.is::<pallet_events::ProviderSettingsUpdated>()
        || event.is::<pallet_events::ProviderMultiaddrUpdated>()
        || event.is::<pallet_events::DeregisterAnnounced>()
        || event.is::<pallet_events::DeregisterCancelled>()
        || event.is::<pallet_events::ProviderDeregistered>()
        || event.is::<pallet_events::ProviderStakeAdded>()
        || event.is::<pallet_events::ChallengeSlashed>()
}

/// Decode the relevant events of one block into [`BlockEvent`]s, each once;
/// other events are skipped without decoding.
///
/// A membership-changing event whose fields fail to decode is escalated
/// rather than dropped: unlike the other event kinds, silently missing one
/// means a revocation is never applied and survives for the full
/// `--auth-cache-ttl` on a node that is otherwise connected and healthy. Any
/// other relevant event that fails to decode is logged and skipped:
/// - a missed [`BlockEvent`] is covered by the coordinators' safety-net scans;
/// - after a missed [`BlockEvent::ProviderChanged`], the next one for the
///   provider corrects the state, except after `ProviderDeregistered`: then
///   only the
///   next full state read (reconnect, runtime upgrade or unreadable block)
///   corrects the state.
///
/// Returns `None` when the event list itself does not decode with the block's
/// metadata. The iteration cannot continue past that point, so every later
/// event of the block is unknown, `System::CodeUpdated` included. The caller
/// reports the block as unreadable.
pub fn decode_block_events(
    events: &subxt::events::Events<PolkadotConfig>,
    block_number: u32,
) -> Option<Vec<BlockEvent>> {
    let mut block_events = Vec::new();
    for event in events.iter() {
        let event = match event {
            Ok(event) => event,
            Err(e) => {
                tracing::warn!(
                    "failed to decode the events of block {block_number}; treating the block \
                     as unreadable: {e}"
                );
                return None;
            }
        };
        if event.is::<system_events::CodeUpdated>() {
            block_events.push(BlockEvent::RuntimeUpgraded {
                at_block: block_number,
            });
            continue;
        }
        // Only events a coordinator uses are decoded; the check compares
        // names, which is cheaper than a decode.
        let membership = is_membership_event(&event);
        if !membership && !is_other_relevant_event(&event) {
            continue;
        }
        match event.decode_as::<Event>() {
            Ok(Event::StorageProvider(decoded)) => {
                block_events.extend(to_block_events(decoded));
            }
            Ok(_) => {}
            Err(e) if membership => block_events.push(escalate_membership_decode_failure(
                event.pallet_name(),
                event.event_name(),
                block_number,
                e,
            )),
            Err(e) => tracing::warn!(
                "failed to decode {}::{} against the static bindings: {e}",
                event.pallet_name(),
                event.event_name(),
            ),
        }
    }
    Some(block_events)
}

/// The coordinator-relevant [`BlockEvent`]s for a decoded storage-provider
/// event: none, one, or the event's own [`BlockEvent`] followed by
/// [`BlockEvent::ProviderChanged`] when the event also changes the provider's
/// stake or `committed_bytes`.
fn to_block_events(event: StorageProviderEvent) -> impl Iterator<Item = BlockEvent> {
    let provider_changed = |provider: subxt::utils::AccountId32| BlockEvent::ProviderChanged {
        provider: AccountId32::new(provider.0),
    };
    let (own_event, refreshed_provider) = match event {
        StorageProviderEvent::ChallengeCreated {
            challenge_id,
            bucket_id,
            provider,
            ..
        } => (
            Some(BlockEvent::ChallengeCreated {
                deadline: challenge_id.deadline,
                index: challenge_id.index,
                bucket_id,
                provider: AccountId32::new(provider.0),
            }),
            None,
        ),
        StorageProviderEvent::ReplicaAgreementEstablished {
            bucket_id,
            provider,
            ..
        } => (
            Some(BlockEvent::ReplicaAgreementEstablished {
                bucket_id,
                provider: AccountId32::new(provider.0),
            }),
            Some(provider),
        ),
        StorageProviderEvent::BucketCheckpointed { bucket_id, .. } => {
            (Some(BlockEvent::BucketCheckpointed { bucket_id }), None)
        }
        StorageProviderEvent::BucketCreated { bucket_id, .. }
        | StorageProviderEvent::MemberSet { bucket_id, .. }
        | StorageProviderEvent::MemberRemoved { bucket_id, .. }
        | StorageProviderEvent::BucketDeleted { bucket_id }
        | StorageProviderEvent::BucketVisibilityChanged { bucket_id, .. }
        | StorageProviderEvent::AgreementExtended { bucket_id, .. } => (
            Some(BlockEvent::BucketMembershipChanged { bucket_id }),
            None,
        ),
        StorageProviderEvent::SlashedProviderRemoved {
            bucket_id,
            provider,
            ..
        }
        | StorageProviderEvent::StorageAgreementEstablished {
            bucket_id,
            provider,
            ..
        }
        | StorageProviderEvent::AgreementToppedUp {
            bucket_id,
            provider,
            ..
        }
        | StorageProviderEvent::AgreementEnded {
            bucket_id,
            provider,
            ..
        } => (
            Some(BlockEvent::BucketMembershipChanged { bucket_id }),
            Some(provider),
        ),
        StorageProviderEvent::ProviderDeregistered { provider, .. }
        | StorageProviderEvent::ProviderRegistered { provider, .. }
        | StorageProviderEvent::ProviderSettingsUpdated { provider, .. }
        | StorageProviderEvent::ProviderMultiaddrUpdated { provider, .. }
        | StorageProviderEvent::DeregisterAnnounced { provider, .. }
        | StorageProviderEvent::DeregisterCancelled { provider }
        | StorageProviderEvent::ProviderStakeAdded { provider, .. }
        | StorageProviderEvent::ChallengeSlashed { provider, .. } => {
            (Some(provider_changed(provider)), None)
        }
        // A new arm above also needs a check in `is_membership_event` or
        // `is_other_relevant_event`; without it, `decode_block_events`
        // skips that event.
        _ => (None, None),
    };
    own_event
        .into_iter()
        .chain(refreshed_provider.map(provider_changed))
}

/// A membership event that failed to decode against the static bindings is
/// treated as unknown-scope rather than dropped: which bucket changed can no
/// longer be named, so every cached member set is invalidated instead, the
/// same reaction as a lagged or restarted feed - but via a variant of its own,
/// since the other coordinators have no reason to run their full-scan
/// reaction to this.
fn escalate_membership_decode_failure(
    pallet: &str,
    event_name: &str,
    block_number: u32,
    err: impl std::fmt::Display,
) -> BlockEvent {
    tracing::warn!(
        "failed to decode {pallet}::{event_name} at block {block_number} against the static \
         bindings; treating as an unknown membership change: {err}"
    );
    BlockEvent::MembershipScopeUnknown {
        at_block: block_number,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use storage_subxt::api::runtime_types::pallet_storage_provider::types::ChallengeId;
    use storage_subxt::api::runtime_types::storage_primitives::{
        agreement_term::{AgreementTerms, BucketTarget},
        Commitment,
    };

    #[test]
    fn replica_agreement_established_maps_bucket_and_account() {
        let ev = StorageProviderEvent::ReplicaAgreementEstablished {
            bucket_id: 11,
            provider: subxt::utils::AccountId32([4u8; 32]),
            owner: subxt::utils::AccountId32([2u8; 32]),
            terms: AgreementTerms {
                owner: subxt::utils::AccountId32([2u8; 32]),
                max_bytes: 1024,
                duration: 100,
                price_per_byte: 1,
                valid_until: 50,
                nonce: 1,
                bucket: BucketTarget::Existing(11),
                replica_params: None,
            },
            expires_at: 150,
        };
        let mut events = to_block_events(ev);
        let Some(BlockEvent::ReplicaAgreementEstablished {
            bucket_id,
            provider,
        }) = events.next()
        else {
            panic!("expected ReplicaAgreementEstablished");
        };
        assert_eq!(bucket_id, 11);
        assert_eq!(provider, AccountId32::new([4u8; 32]));
        // The replica agreement adds to the provider's `committed_bytes`.
        assert!(matches!(
            events.next(),
            Some(BlockEvent::ProviderChanged { provider }) if provider == AccountId32::new([4u8; 32])
        ));
        assert!(events.next().is_none());
    }

    #[test]
    fn stake_and_slash_events_refresh_the_provider() {
        let provider = subxt::utils::AccountId32([4u8; 32]);
        let events = [
            StorageProviderEvent::ProviderStakeAdded {
                provider,
                amount: 1,
                total_stake: 2,
            },
            StorageProviderEvent::ChallengeSlashed {
                challenge_id: ChallengeId {
                    deadline: 1,
                    index: 0,
                },
                provider,
                slashed_amount: 2,
            },
        ];
        for event in events {
            assert!(matches!(
                to_block_events(event).next(),
                Some(BlockEvent::ProviderChanged { provider }) if provider == AccountId32::new([4u8; 32])
            ));
        }
    }

    #[test]
    fn bucket_checkpointed_maps_bucket_id() {
        let checkpointed = StorageProviderEvent::BucketCheckpointed {
            bucket_id: 22,
            commitment: Commitment {
                mmr_root: subxt::utils::H256([1u8; 32]),
                start_seq: 0,
                leaf_count: 1,
            },
            providers: vec![subxt::utils::AccountId32([4u8; 32])],
        };
        assert!(matches!(
            to_block_events(checkpointed).next(),
            Some(BlockEvent::BucketCheckpointed { bucket_id: 22 })
        ));
    }

    #[test]
    fn challenge_created_maps_id_and_account() {
        let ev = StorageProviderEvent::ChallengeCreated {
            challenge_id: ChallengeId {
                deadline: 1234,
                index: 7,
            },
            bucket_id: 42,
            provider: subxt::utils::AccountId32([5u8; 32]),
            challenger: subxt::utils::AccountId32([9u8; 32]),
            respond_by: 1234,
        };
        let Some(BlockEvent::ChallengeCreated {
            deadline,
            index,
            bucket_id,
            provider,
        }) = to_block_events(ev).next()
        else {
            panic!("expected ChallengeCreated");
        };
        assert_eq!(deadline, 1234);
        assert_eq!(index, 7);
        assert_eq!(bucket_id, 42);
        assert_eq!(provider, AccountId32::new([5u8; 32]));
    }

    #[test]
    fn bucket_created_maps_bucket_id() {
        let ev = StorageProviderEvent::BucketCreated {
            bucket_id: 9,
            admin: subxt::utils::AccountId32([4u8; 32]),
        };
        assert!(matches!(
            to_block_events(ev).next(),
            Some(BlockEvent::BucketMembershipChanged { bucket_id: 9 })
        ));
    }

    #[test]
    fn member_set_maps_bucket_id() {
        use storage_subxt::api::runtime_types::storage_primitives::Role;

        let ev = StorageProviderEvent::MemberSet {
            bucket_id: 7,
            member: subxt::utils::AccountId32([3u8; 32]),
            role: Role::Writer,
        };
        assert!(matches!(
            to_block_events(ev).next(),
            Some(BlockEvent::BucketMembershipChanged { bucket_id: 7 })
        ));
    }

    #[test]
    fn member_removed_maps_bucket_id() {
        let ev = StorageProviderEvent::MemberRemoved {
            bucket_id: 7,
            member: subxt::utils::AccountId32([3u8; 32]),
        };
        assert!(matches!(
            to_block_events(ev).next(),
            Some(BlockEvent::BucketMembershipChanged { bucket_id: 7 })
        ));
    }

    #[test]
    fn bucket_deleted_maps_bucket_id() {
        let ev = StorageProviderEvent::BucketDeleted { bucket_id: 8 };
        assert!(matches!(
            to_block_events(ev).next(),
            Some(BlockEvent::BucketMembershipChanged { bucket_id: 8 })
        ));
    }

    #[test]
    fn bucket_visibility_changed_maps_bucket_id() {
        use storage_subxt::api::runtime_types::storage_primitives::Visibility;

        let ev = StorageProviderEvent::BucketVisibilityChanged {
            bucket_id: 6,
            visibility: Visibility::Private,
        };
        assert!(matches!(
            to_block_events(ev).next(),
            Some(BlockEvent::BucketMembershipChanged { bucket_id: 6 })
        ));
    }

    #[test]
    fn provider_and_agreement_events_map_bucket_id() {
        let provider = || subxt::utils::AccountId32([3u8; 32]);
        let events = [
            StorageProviderEvent::SlashedProviderRemoved {
                bucket_id: 13,
                provider: provider(),
                payment_returned_to_owner: 0,
            },
            StorageProviderEvent::StorageAgreementEstablished {
                bucket_id: 14,
                provider: provider(),
                owner: subxt::utils::AccountId32([2u8; 32]),
                terms: AgreementTerms {
                    owner: subxt::utils::AccountId32([2u8; 32]),
                    max_bytes: 1024,
                    duration: 100,
                    price_per_byte: 1,
                    valid_until: 50,
                    nonce: 1,
                    bucket: BucketTarget::Existing(14),
                    replica_params: None,
                },
                expires_at: 150,
            },
            StorageProviderEvent::AgreementToppedUp {
                bucket_id: 15,
                provider: provider(),
                amount: 1,
                new_max_bytes: 2048,
            },
            StorageProviderEvent::AgreementEnded {
                bucket_id: 16,
                provider: provider(),
                payment_to_provider: 0,
                burned: 0,
            },
            StorageProviderEvent::AgreementExtended {
                bucket_id: 17,
                provider: provider(),
                new_expires_at: 300,
                payment: 1,
            },
        ];

        for (event, expected) in events.into_iter().zip(13u64..) {
            let mut block_events = to_block_events(event);
            assert!(
                matches!(
                    block_events.next(),
                    Some(BlockEvent::BucketMembershipChanged { bucket_id }) if bucket_id == expected
                ),
                "bucket {expected}"
            );
            // Every event here but `AgreementExtended` changes the provider's
            // stake or `committed_bytes`.
            let refreshes_provider = matches!(
                block_events.next(),
                Some(BlockEvent::ProviderChanged { provider })
                    if provider == AccountId32::new([3u8; 32])
            );
            assert_eq!(refreshes_provider, expected != 17, "bucket {expected}");
        }
    }

    #[test]
    fn undecodable_membership_event_escalates_to_membership_scope_unknown() {
        // A membership event has no bucket id left to invalidate once its
        // fields fail to decode, unlike every other event kind here - so it
        // must escalate to invalidating every cached bucket rather than being
        // dropped. It must not reuse `Resubscribed`: nothing reconnected, and
        // that variant also drives a full chain scan in two other
        // coordinators that have nothing to do with membership.
        let event = escalate_membership_decode_failure(
            "StorageProvider",
            "MemberSet",
            42,
            "field shape drifted from the static bindings",
        );
        assert!(matches!(
            event,
            BlockEvent::MembershipScopeUnknown { at_block: 42 }
        ));
    }
}
