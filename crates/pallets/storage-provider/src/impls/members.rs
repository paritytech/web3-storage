// SPDX-License-Identifier: Apache-2.0

use crate::Member;
use crate::*;
use frame_support::{pallet_prelude::*, traits::Consideration};
use storage_primitives::{BucketId, Role};

impl<T: Config> Pallet<T> {
    pub(crate) fn ensure_admin(who: &T::AccountId, bucket_id: BucketId) -> DispatchResult {
        ensure!(
            BucketMembers::<T>::get(bucket_id, who).is_some_and(|m| m.role == Role::Admin),
            Error::<T>::NotBucketAdmin
        );
        Ok(())
    }

    /// Whether `who` owns a primary agreement on the bucket, live or expired
    /// and not yet settled. Reads at most `MaxPrimaryProviders` agreements.
    fn owns_primary_agreement(who: &T::AccountId, bucket_id: BucketId, bucket: &Bucket<T>) -> bool {
        bucket
            .primary_providers
            .iter()
            .any(|p| StorageAgreements::<T>::get(bucket_id, p).is_some_and(|a| &a.owner == who))
    }

    fn is_member(who: &T::AccountId, bucket_id: BucketId) -> bool {
        BucketMembers::<T>::contains_key(bucket_id, who)
    }

    /// The challenger-tier predicate: bucket member (any role) or owner of
    /// any storage agreement on the bucket (replica funders count).
    pub(crate) fn is_authorized(who: &T::AccountId, bucket_id: BucketId) -> bool {
        Self::is_member(who, bucket_id) || AgreementOwners::<T>::contains_key(bucket_id, who)
    }

    /// The private-bucket challenge gate: bucket member or owner of a
    /// *primary* agreement (replica-agreement owners deliberately excluded).
    /// Bounded by `MaxPrimaryProviders` via `bucket.primary_providers`.
    pub(crate) fn is_authorized_for_private(
        who: &T::AccountId,
        bucket_id: BucketId,
        bucket: &Bucket<T>,
    ) -> bool {
        Self::is_member(who, bucket_id) || Self::owns_primary_agreement(who, bucket_id, bucket)
    }

    pub(crate) fn ensure_writer_or_admin(
        who: &T::AccountId,
        bucket_id: BucketId,
    ) -> DispatchResult {
        ensure!(
            BucketMembers::<T>::get(bucket_id, who)
                .is_some_and(|m| m.role == Role::Admin || m.role == Role::Writer),
            Error::<T>::NotBucketWriter
        );
        Ok(())
    }

    /// Removes `bucket_id` from `member`'s reverse index and deletes the
    /// entry when it is the member's last bucket.
    pub(crate) fn remove_from_member_index(member: &T::AccountId, bucket_id: BucketId) {
        MemberBuckets::<T>::mutate_exists(member, |maybe_buckets| {
            if let Some(buckets) = maybe_buckets {
                buckets.retain(|id| *id != bucket_id);
                if buckets.is_empty() {
                    *maybe_buckets = None;
                }
            }
        });
    }

    /// Add or update a member's role on a bucket (callable from other pallets).
    ///
    /// The `caller` must be an Admin of the bucket. Adding a member holds a
    /// storage deposit on `caller`.
    pub fn set_member_internal(
        caller: &T::AccountId,
        bucket_id: BucketId,
        member: T::AccountId,
        role: Role,
    ) -> DispatchResult {
        Buckets::<T>::try_mutate(bucket_id, |maybe_bucket| -> DispatchResult {
            let bucket = maybe_bucket.as_mut().ok_or(Error::<T>::BucketNotFound)?;

            Self::ensure_admin(caller, bucket_id)?;

            if let Some(mut existing) = BucketMembers::<T>::get(bucket_id, &member) {
                if existing.role == Role::Admin && role != Role::Admin {
                    // Admins can only demote themselves, never another admin.
                    ensure!(member == *caller, Error::<T>::CannotDemoteAdmin);
                    // And even self-demotion must leave at least one admin.
                    ensure!(bucket.admin_count > 1, Error::<T>::LastAdminCannotBeRemoved);
                    // The owner of a primary agreement stays an admin.
                    ensure!(
                        !Self::owns_primary_agreement(caller, bucket_id, bucket),
                        Error::<T>::OwnsPrimaryAgreement
                    );
                    bucket.admin_count = bucket.admin_count.saturating_sub(1);
                } else if existing.role != Role::Admin && role == Role::Admin {
                    bucket.admin_count = bucket.admin_count.saturating_add(1);
                }
                existing.role = role;
                BucketMembers::<T>::insert(bucket_id, &member, existing);
            } else {
                ensure!(
                    bucket.member_count < T::MaxMembers::get(),
                    Error::<T>::TooManyMembers
                );
                let new_member = Member {
                    role,
                    depositor: caller.clone(),
                    deposit: T::StorageDeposit::new(caller, Self::member_footprint())?,
                };

                MemberBuckets::<T>::try_mutate(&member, |buckets| {
                    if !buckets.contains(&bucket_id) {
                        buckets
                            .try_push(bucket_id)
                            .map_err(|_| Error::<T>::TooManyBucketsForMember)
                    } else {
                        Ok(())
                    }
                })?;

                BucketMembers::<T>::insert(bucket_id, &member, new_member);
                bucket.member_count = bucket.member_count.saturating_add(1);
                if role == Role::Admin {
                    bucket.admin_count = bucket.admin_count.saturating_add(1);
                }
            }

            Self::deposit_event(Event::MemberSet {
                bucket_id,
                member,
                role,
            });

            Ok(())
        })
    }

    /// Remove a member from a bucket (callable from other pallets).
    ///
    /// The `caller` must be an Admin of the bucket. Releases the entry's
    /// storage deposit to the admin that added the member.
    pub fn remove_member_internal(
        caller: &T::AccountId,
        bucket_id: BucketId,
        member: T::AccountId,
    ) -> DispatchResult {
        Buckets::<T>::try_mutate(bucket_id, |maybe_bucket| -> DispatchResult {
            let bucket = maybe_bucket.as_mut().ok_or(Error::<T>::BucketNotFound)?;

            Self::ensure_admin(caller, bucket_id)?;

            let removed =
                BucketMembers::<T>::get(bucket_id, &member).ok_or(Error::<T>::MemberNotFound)?;

            if removed.role == Role::Admin {
                // Admins can only remove themselves, never another admin.
                ensure!(member == *caller, Error::<T>::CannotDemoteAdmin);
                // And even self-removal must leave at least one admin.
                ensure!(bucket.admin_count > 1, Error::<T>::LastAdminCannotBeRemoved);
                // The owner of a primary agreement stays an admin.
                ensure!(
                    !Self::owns_primary_agreement(caller, bucket_id, bucket),
                    Error::<T>::OwnsPrimaryAgreement
                );
                bucket.admin_count = bucket.admin_count.saturating_sub(1);
            }

            BucketMembers::<T>::remove(bucket_id, &member);
            bucket.member_count = bucket.member_count.saturating_sub(1);
            removed.deposit.drop(&removed.depositor)?;
            Self::remove_from_member_index(&member, bucket_id);

            Self::deposit_event(Event::MemberRemoved { bucket_id, member });

            Ok(())
        })
    }
}
