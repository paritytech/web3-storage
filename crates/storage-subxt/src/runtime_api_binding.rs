// SPDX-License-Identifier: Apache-2.0

//! Runtime API response types with the storage runtime's concrete parameters.

use crate::api::runtime_types;

pub type ProviderInfoResponse =
    runtime_types::pallet_storage_provider::runtime_api::ProviderInfoResponse<
        ::core::primitive::u128,
        ::core::primitive::u32,
    >;

pub type AgreementResponse = runtime_types::pallet_storage_provider::runtime_api::AgreementResponse<
    subxt::utils::AccountId32,
    ::core::primitive::u128,
    ::core::primitive::u32,
>;

pub type ChallengeResponse = runtime_types::pallet_storage_provider::runtime_api::ChallengeResponse<
    subxt::utils::AccountId32,
    ::core::primitive::u128,
    ::core::primitive::u32,
>;
