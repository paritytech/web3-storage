// SPDX-License-Identifier: Apache-2.0

//! Storage-deposit footprints: one fixed size per record kind, priced by
//! [`Config::StorageDeposit`]. Fixed sizes mean a ticket never has to be
//! updated while its record exists.

use crate::{Member, *};
use frame_support::{pallet_prelude::*, traits::Footprint};
use storage_primitives::{AgreementId, BucketId, Commitment, Visibility};

impl<T: Config> Pallet<T> {
    /// A provider record.
    pub fn provider_footprint() -> Footprint {
        Footprint::from_mel::<ProviderInfo<T>>()
    }

    /// A `BucketMembers` entry together with the `MemberBuckets` key of the
    /// same membership. Counts one item with the size of an account, a
    /// `Member` and a bucket id.
    pub fn member_footprint() -> Footprint {
        Footprint::from_parts(
            1,
            Member::<T>::max_encoded_len()
                + T::AccountId::max_encoded_len()
                + BucketId::max_encoded_len(),
        )
    }

    /// An agreement record.
    pub fn agreement_footprint() -> Footprint {
        Footprint::from_mel::<StorageAgreement<T>>()
    }

    /// A bucket record as `create_bucket` writes it: no primary providers, no
    /// snapshot. The creator's member entry has its own deposit. A primary slot seeded at creation is paid for
    /// by the agreement deposit.
    pub fn bucket_footprint() -> Footprint {
        let no_frozen_start_seq = 1;
        let empty_primary_providers = 1;
        let no_snapshot = 1;
        let size = 2 * u32::max_encoded_len()
            + AgreementId::max_encoded_len()
            + Visibility::max_encoded_len()
            + no_frozen_start_seq
            + u32::max_encoded_len()
            + empty_primary_providers
            + no_snapshot
            + <[(u32, Commitment); 6]>::max_encoded_len()
            + u32::max_encoded_len()
            + T::AccountId::max_encoded_len()
            + TicketOf::<T>::max_encoded_len();
        Footprint::from_parts(1, size)
    }
}
