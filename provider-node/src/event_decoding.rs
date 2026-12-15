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
        || event.is::<pallet_events::StorageAgreementEstablished>()
        || event.is::<pallet_events::AgreementToppedUp>()
        || event.is::<pallet_events::AgreementExtended>()
        || event.is::<pallet_events::AgreementEnded>()
        || event.is::<pallet_events::ProviderRegistered>()
        || event.is::<pallet_events::ProviderSettingsUpdated>()
        || event.is::<pallet_events::ProviderMultiaddrUpdated>()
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
/// - a missed [`BlockEvent`] is covered by the coordinators' periodic scans;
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
/// event: the [`BlockEvent`] that the chain-state coordinator broadcasts, if
/// any, and [`BlockEvent::ProviderChanged`] when the event changes the
/// provider's record (lifecycle, settings, stake or `committed_bytes`). The
/// order has no effect: the chain-state coordinator reads the provider record
/// after it has handled all events of the block.
fn to_block_events(event: StorageProviderEvent) -> impl Iterator<Item = BlockEvent> {
    let (block_event, refreshed_provider) = match event {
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
        StorageProviderEvent::BucketCheckpointed {
            bucket_id,
            commitment,
            ..
        } => (
            Some(BlockEvent::BucketCheckpointed {
                bucket_id,
                start_seq: commitment.start_seq,
            }),
            None,
        ),
        StorageProviderEvent::BucketDeleted { bucket_id } => {
            (Some(BlockEvent::BucketDeleted { bucket_id }), None)
        }
        StorageProviderEvent::BucketCreated { bucket_id, .. }
        | StorageProviderEvent::MemberSet { bucket_id, .. }
        | StorageProviderEvent::MemberRemoved { bucket_id, .. }
        | StorageProviderEvent::BucketVisibilityChanged { bucket_id, .. } => (
            Some(BlockEvent::BucketMembershipChanged { bucket_id }),
            None,
        ),
        StorageProviderEvent::AgreementExtended {
            bucket_id,
            provider,
            ..
        } => (
            Some(BlockEvent::AgreementChanged {
                bucket_id,
                provider: AccountId32::new(provider.0),
            }),
            None,
        ),
        StorageProviderEvent::StorageAgreementEstablished {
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
            Some(BlockEvent::AgreementChanged {
                bucket_id,
                provider: AccountId32::new(provider.0),
            }),
            Some(provider),
        ),
        StorageProviderEvent::SlashedProviderRemoved {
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
        | StorageProviderEvent::ProviderStakeAdded { provider, .. }
        | StorageProviderEvent::ChallengeSlashed { provider, .. } => (None, Some(provider)),
        // A new arm above also needs a check in `is_membership_event` or
        // `is_other_relevant_event`; without it, `decode_block_events`
        // skips that event.
        _ => (None, None),
    };
    block_event.into_iter().chain(
        refreshed_provider.map(|provider| BlockEvent::ProviderChanged {
            provider: AccountId32::new(provider.0),
        }),
    )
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

    fn block_events(event: StorageProviderEvent) -> Vec<BlockEvent> {
        to_block_events(event).collect()
    }

    fn membership_changed(bucket_id: u64) -> BlockEvent {
        BlockEvent::BucketMembershipChanged { bucket_id }
    }

    fn agreement_changed(bucket_id: u64, account_byte: u8) -> BlockEvent {
        BlockEvent::AgreementChanged {
            bucket_id,
            provider: AccountId32::new([account_byte; 32]),
        }
    }

    fn provider_changed(account_byte: u8) -> BlockEvent {
        BlockEvent::ProviderChanged {
            provider: AccountId32::new([account_byte; 32]),
        }
    }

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
        // The replica agreement adds to the provider's `committed_bytes`.
        assert_eq!(
            block_events(ev),
            [
                BlockEvent::ReplicaAgreementEstablished {
                    bucket_id: 11,
                    provider: AccountId32::new([4u8; 32]),
                },
                provider_changed(4),
            ]
        );
    }

    #[test]
    fn provider_record_events_refresh_the_provider() {
        use storage_subxt::api::runtime_types::{
            bounded_collections::bounded_vec::BoundedVec,
            pallet_storage_provider::types::ProviderSettings,
        };

        let provider = subxt::utils::AccountId32([4u8; 32]);
        let events = [
            StorageProviderEvent::ProviderRegistered { provider, stake: 1 },
            StorageProviderEvent::ProviderDeregistered {
                provider,
                stake_returned: 1,
            },
            StorageProviderEvent::ProviderSettingsUpdated {
                provider,
                settings: ProviderSettings {
                    min_duration: 1,
                    max_duration: 2,
                    price_per_byte: 1,
                    accepting_primary: true,
                    replica_sync_price: None,
                    accepting_extensions: true,
                    max_capacity: 0,
                    min_agreement_bytes: 1,
                },
            },
            StorageProviderEvent::ProviderMultiaddrUpdated {
                provider,
                multiaddr: BoundedVec(vec![]),
            },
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
            assert_eq!(block_events(event), [provider_changed(4)]);
        }
    }

    #[test]
    fn bucket_checkpointed_maps_bucket_id_and_start_seq() {
        let checkpointed = StorageProviderEvent::BucketCheckpointed {
            bucket_id: 22,
            commitment: Commitment {
                mmr_root: subxt::utils::H256([1u8; 32]),
                start_seq: 5,
                leaf_count: 1,
            },
            providers: vec![subxt::utils::AccountId32([4u8; 32])],
        };
        assert_eq!(
            block_events(checkpointed),
            [BlockEvent::BucketCheckpointed {
                bucket_id: 22,
                start_seq: 5
            }]
        );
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
        assert_eq!(
            block_events(ev),
            [BlockEvent::ChallengeCreated {
                deadline: 1234,
                index: 7,
                bucket_id: 42,
                provider: AccountId32::new([5u8; 32]),
            }]
        );
    }

    #[test]
    fn bucket_created_maps_bucket_id() {
        let ev = StorageProviderEvent::BucketCreated {
            bucket_id: 9,
            admin: subxt::utils::AccountId32([4u8; 32]),
        };
        assert_eq!(block_events(ev), [membership_changed(9)]);
    }

    #[test]
    fn member_set_maps_bucket_id() {
        use storage_subxt::api::runtime_types::storage_primitives::Role;

        let ev = StorageProviderEvent::MemberSet {
            bucket_id: 7,
            member: subxt::utils::AccountId32([3u8; 32]),
            role: Role::Writer,
        };
        assert_eq!(block_events(ev), [membership_changed(7)]);
    }

    #[test]
    fn member_removed_maps_bucket_id() {
        let ev = StorageProviderEvent::MemberRemoved {
            bucket_id: 7,
            member: subxt::utils::AccountId32([3u8; 32]),
        };
        assert_eq!(block_events(ev), [membership_changed(7)]);
    }

    #[test]
    fn bucket_deleted_maps_bucket_id() {
        let ev = StorageProviderEvent::BucketDeleted { bucket_id: 8 };
        assert_eq!(
            block_events(ev),
            [BlockEvent::BucketDeleted { bucket_id: 8 }]
        );
    }

    #[test]
    fn bucket_visibility_changed_maps_bucket_id() {
        use storage_subxt::api::runtime_types::storage_primitives::Visibility;

        let ev = StorageProviderEvent::BucketVisibilityChanged {
            bucket_id: 6,
            visibility: Visibility::Private,
        };
        assert_eq!(block_events(ev), [membership_changed(6)]);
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

        for (event, bucket_id) in events.into_iter().zip(13u64..) {
            // Every event here but `AgreementExtended` (bucket 17) changes the
            // provider's `committed_bytes`. `SlashedProviderRemoved` (bucket
            // 13) invalidates membership; the others are agreement changes.
            let changed = match bucket_id {
                13 => membership_changed(bucket_id),
                _ => agreement_changed(bucket_id, 3),
            };
            let expected = if bucket_id == 17 {
                vec![changed]
            } else {
                vec![changed, provider_changed(3)]
            };
            assert_eq!(block_events(event), expected, "bucket {bucket_id}");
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
