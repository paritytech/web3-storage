// SPDX-License-Identifier: GPL-3.0-only

//! The provider's signing key, built from the `--keyfile` seed.

/// Turning the configured seed into a keypair happens once at startup:
/// `command.rs` stops the node with this error. It never reaches a request,
/// so it is not an HTTP error.
#[derive(Debug, thiserror::Error)]
pub enum SignerSetupError {
    /// The `--keyfile` contents are not a valid seed URI.
    #[error("invalid seed URI: {0}")]
    SecretUri(#[from] subxt_signer::SecretUriError),
    /// The seed parsed but no sr25519 keypair could be derived from it.
    #[error("cannot build keypair from seed: {0}")]
    Keypair(#[from] subxt_signer::sr25519::Error),
}

/// The sr25519 keypair for a seed URI (e.g. `//Alice` or a mnemonic).
pub fn keypair_from_seed(seed: &str) -> Result<subxt_signer::sr25519::Keypair, SignerSetupError> {
    let uri: subxt_signer::SecretUri = seed.parse()?;
    Ok(subxt_signer::sr25519::Keypair::from_uri(&uri)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use provider_http::ProviderState;
    use sp_core::crypto::Ss58Codec;

    /// The node stops at startup when the chain client and `ProviderState`
    /// derive different accounts from one seed, so both parsers must agree on
    /// every seed form an operator can put in a keyfile.
    #[test]
    fn keypair_account_matches_provider_id() {
        let mnemonic = sp_core::crypto::DEV_PHRASE;
        let seeds = [
            "//Alice".to_string(),
            mnemonic.to_string(),
            format!("{mnemonic}//Alice"),
            format!("{mnemonic}///password"),
            format!("0x{}", "11".repeat(32)),
        ];
        for seed in seeds {
            let keypair = keypair_from_seed(&seed).unwrap();
            assert_eq!(
                sp_core::crypto::AccountId32::from(keypair.public_key().0).to_ss58check(),
                ProviderState::provider_id_from_seed(&seed).unwrap(),
                "seed {seed}"
            );
        }
    }

    #[test]
    fn invalid_seed_is_rejected() {
        assert!(matches!(
            keypair_from_seed("bad!seed"),
            Err(SignerSetupError::SecretUri(_))
        ));
        assert!(matches!(
            keypair_from_seed("not a valid mnemonic"),
            Err(SignerSetupError::Keypair(_))
        ));
    }
}
