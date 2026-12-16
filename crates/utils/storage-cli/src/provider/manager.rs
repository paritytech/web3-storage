// SPDX-License-Identifier: Apache-2.0

//! The provider management operations.

use sp_core::crypto::{AccountId32, Ss58AddressFormat, Ss58Codec};
use sp_core::H256;
use storage_client::discovery::{ProviderInfo, ProviderInfoError};
use storage_client::{ProviderClient, ProviderSettings, Signer};

/// Outcome of [`ProviderManager::update_settings`].
#[derive(Debug)]
pub struct SettingsUpdateOutcome {
    /// The settings now on chain: the current ones with the update applied.
    pub settings: ProviderSettings,
    /// The finalized block that includes the update, or `None` when the
    /// update changed nothing and no transaction was submitted.
    pub block_hash: Option<H256>,
}

/// Provider management operations over a connected [`ProviderClient`].
pub struct ProviderManager {
    client: ProviderClient,
    account: AccountId32,
    display_account: String,
}

impl ProviderManager {
    /// Operations over the connected `client`, signed by `signer`. The
    /// account is displayed with `ss58_prefix`.
    pub fn new(client: ProviderClient, signer: &Signer, ss58_prefix: u16) -> Self {
        let account = signer.account_id();
        let display_account =
            account.to_ss58check_with_version(Ss58AddressFormat::custom(ss58_prefix));
        Self {
            client,
            account,
            display_account,
        }
    }

    /// The signing account in the chain's SS58 encoding.
    pub fn account(&self) -> &str {
        &self.display_account
    }

    /// The signing account's provider record. Rejects an unregistered
    /// account.
    async fn registered_provider(&self) -> Result<ProviderInfo, ProviderInfoError> {
        self.client
            .get_provider_info(&self.account)
            .await?
            .ok_or_else(|| ProviderInfoError::NotRegistered {
                account: self.display_account.clone(),
            })
    }

    /// Register the signing account as a provider.
    ///
    /// Rejects an empty multiaddr, a zero stake, and an account that is
    /// already registered. The chain still enforces its minimum stake, its
    /// multiaddr length limit and the public key length.
    pub async fn register(
        &self,
        multiaddr: String,
        public_key: Vec<u8>,
        stake: u128,
    ) -> Result<H256, ProviderInfoError> {
        if self
            .client
            .get_provider_info(&self.account)
            .await?
            .is_some()
        {
            return Err(ProviderInfoError::AlreadyRegistered {
                account: self.display_account.clone(),
            });
        }
        let tx = self.client.register(multiaddr, public_key, stake).await?;
        Ok(tx.block_hash)
    }

    /// Submit the settings `update` returns for the signing account's
    /// current settings.
    ///
    /// Rejects an unregistered account and new settings the chain would
    /// reject (see [`ProviderSettings::validate`]). Submits nothing when the
    /// new settings equal the current ones.
    pub async fn update_settings(
        &self,
        update: impl FnOnce(&ProviderSettings) -> ProviderSettings,
    ) -> Result<SettingsUpdateOutcome, ProviderInfoError> {
        let provider = self.registered_provider().await?;
        let min_stake_per_byte = self.client.min_stake_per_byte().await?;
        let settings = update(&provider.settings());
        settings.validate(
            &provider.multiaddr,
            provider.committed_bytes,
            provider.stake,
            min_stake_per_byte,
        )?;

        if settings == provider.settings() {
            return Ok(SettingsUpdateOutcome {
                settings,
                block_hash: None,
            });
        }

        let tx = self.client.update_settings(settings.clone()).await?;
        Ok(SettingsUpdateOutcome {
            settings,
            block_hash: Some(tx.block_hash),
        })
    }

    /// Deregister the signing account and release its stake.
    ///
    /// Rejects an unregistered account and a provider with committed bytes.
    /// The pallet also rejects a provider with pending challenges.
    pub async fn deregister(&self) -> Result<H256, ProviderInfoError> {
        let provider = self.registered_provider().await?;
        provider.check_deregister(&self.display_account)?;
        let tx = self.client.deregister().await?;
        Ok(tx.block_hash)
    }
}
