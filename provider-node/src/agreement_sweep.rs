// SPDX-License-Identifier: GPL-3.0-only

//! Adapter connecting the agreement sweep crate to the node's chain
//! connection.

use crate::chain_connection::{self, ChainWatch};
use crate::subxt_client::{fetch_current_anchor_block, subxt_account};
use provider_agreement_sweep::{AgreementSnapshot, AgreementSource, ProviderAgreement};
use provider_types::ChainClientError;
use sp_runtime::AccountId32;

/// [`AgreementSource`] over the node's shared chain connection.
pub struct ChainAgreementSource {
    chain_rx: ChainWatch,
    provider_account: AccountId32,
}

impl ChainAgreementSource {
    pub fn new(chain_rx: ChainWatch, provider_account: AccountId32) -> Self {
        Self {
            chain_rx,
            provider_account,
        }
    }
}

#[async_trait::async_trait]
impl AgreementSource for ChainAgreementSource {
    async fn agreements(&self) -> Result<AgreementSnapshot, ChainClientError> {
        let at = chain_connection::current_api(&self.chain_rx)
            .map_err(|e| ChainClientError::query("chain connection", e))?
            .at_current_block()
            .await
            .map_err(|e| ChainClientError::query("current block", e))?;
        let anchor_block = fetch_current_anchor_block(&at).await?;
        let agreements = at
            .runtime_apis()
            .call(
                storage_subxt::api::runtime_apis()
                    .storage_provider_api()
                    .provider_agreements(subxt_account(&self.provider_account))
                    .unvalidated(),
            )
            .await
            .map_err(|e| ChainClientError::query("provider agreements", e))?
            .into_iter()
            .map(|a| ProviderAgreement {
                bucket_id: a.bucket_id,
                max_bytes: a.max_bytes,
                expires_at: a.expires_at,
            })
            .collect();
        Ok(AgreementSnapshot {
            anchor_block,
            agreements,
        })
    }
}
