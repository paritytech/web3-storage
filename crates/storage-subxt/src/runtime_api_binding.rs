// SPDX-License-Identifier: Apache-2.0

//! Runtime API response types with the storage runtime's concrete parameters.

use crate::api::runtime_types::pallet_storage_provider::runtime_api;
use subxt::utils::AccountId32;

/// Response of the `provider_info` and `providers` runtime APIs.
pub type ProviderInfoResponse = runtime_api::ProviderInfoResponse<u128, u32>;

/// Response of the agreement runtime APIs.
pub type AgreementResponse = runtime_api::AgreementResponse<AccountId32, u128, u32>;

/// Response of the challenge runtime APIs.
pub type ChallengeResponse = runtime_api::ChallengeResponse<AccountId32, u128, u32>;
