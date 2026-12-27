// SPDX-License-Identifier: Apache-2.0

use crate::cli::GlobalArgs;
use anyhow::{bail, Context, Result};
use clap::Args;
use provider_types::KeyScheme;
use sp_core::crypto::{ExposeSecret, Ss58Codec};
use std::path::{Path, PathBuf};
use storage_client::{ClientConfig, Signer};

/// Bucket identifier on chain (alias of `storage_primitives::BucketId`, a `u64`).
pub type BucketId = u64;

/// Secret of the client account: it owns or is a member of the target buckets,
/// pays for prepared agreements and signs every provider request.
#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
pub struct ClientKey {
    /// Secret URI (SURI) of the client account, e.g. "//Bob".
    #[arg(long, value_name = "SURI")]
    pub client_suri: Option<String>,

    /// File with the client account's SURI, or the JSON keyfile `provider
    /// generate-key` writes. It must not be group- or world-readable
    /// (permissions <= 0600 on Unix).
    #[arg(long, value_name = "FILE")]
    pub client_keyfile: Option<PathBuf>,
}

impl ClientKey {
    pub fn suri(&self) -> Result<String> {
        resolve_secret(self.client_suri.as_deref(), self.client_keyfile.as_deref())
    }
}

/// Secret of the provider account. One of the two is required, but not by
/// clap: the provider config file can supply the keyfile.
#[derive(Debug, Args)]
#[group(multiple = false)]
pub struct ProviderKey {
    /// Secret URI (SURI) of the provider account, e.g. "//Alice".
    #[arg(long, value_name = "SURI")]
    pub provider_suri: Option<String>,

    /// File with the provider account's SURI, or the JSON keyfile `provider
    /// generate-key` writes: the file the provider node's `--keyfile` reads.
    /// It must not be group- or world-readable (permissions <= 0600 on Unix).
    #[arg(long, value_name = "FILE")]
    pub provider_keyfile: Option<PathBuf>,
}

impl ProviderKey {
    pub fn suri(&self) -> Result<String> {
        resolve_secret(
            self.provider_suri.as_deref(),
            self.provider_keyfile.as_deref(),
        )
    }

    /// The secret and the scheme of the provider's signing key. The scheme
    /// is the `keyScheme` of a JSON keyfile, else `key_scheme_flag`, else
    /// sr25519. A flag that differs from the keyfile's `keyScheme` is an
    /// error.
    pub fn signing_key(&self, key_scheme_flag: Option<KeyScheme>) -> Result<(String, KeyScheme)> {
        if let (None, Some(path)) = (&self.provider_suri, &self.provider_keyfile) {
            let keyfile = provider_types::read_keyfile(path, key_scheme_flag)?;
            return Ok((keyfile.seed.expose_secret().clone(), keyfile.key_scheme));
        }
        Ok((self.suri()?, key_scheme_flag.unwrap_or_default()))
    }
}

/// The SURI given inline, or else the secret in the keyfile. A keyfile is the
/// JSON file `provider generate-key` writes or a plain seed; it must not be
/// group- or world-readable.
fn resolve_secret(suri: Option<&str>, keyfile: Option<&Path>) -> Result<String> {
    match (suri, keyfile) {
        (Some(suri), _) => Ok(suri.to_string()),
        (None, Some(path)) => Ok(provider_types::read_keyfile(path, None)?
            .seed
            .expose_secret()
            .clone()),
        (None, None) => bail!(
            "no account: pass --provider-suri or --provider-keyfile, or set keyfile in the provider config file"
        ),
    }
}

/// Build the client config (chain RPC + provider URL) from the global flags.
pub fn build_config(global: &GlobalArgs) -> ClientConfig {
    ClientConfig {
        chain_ws_url: global.chain_rpc.clone(),
        provider_urls: vec![global.provider_url.clone()],
        ..Default::default()
    }
}

/// The sr25519 account signer for a SURI.
pub fn signer_from_suri(suri: &str) -> Result<Signer> {
    Signer::from_seed(suri).context("failed to derive keypair from SURI")
}

/// The SS58 address of the signer's account.
pub fn account_ss58(signer: &Signer) -> String {
    signer.account_id().to_ss58check()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    /// A `ProviderKey` with only `--provider-keyfile` set.
    pub(crate) fn provider_keyfile(path: PathBuf) -> ProviderKey {
        ProviderKey {
            provider_suri: None,
            provider_keyfile: Some(path),
        }
    }

    /// Write `contents` with the permissions a keyfile flag requires.
    fn write_keyfile(path: &std::path::Path, contents: &str) {
        std::fs::write(path, contents).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    /// `--provider-keyfile` reads the JSON keyfile the provider node's
    /// `--keyfile` reads, so an operator passes the same file to both
    /// programs.
    #[test]
    fn provider_key_reads_json_keyfile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("provider.json");
        write_keyfile(
            &path,
            r#"{"secretPhrase": "//Dave", "ss58Address": "5abc"}"#,
        );
        assert_eq!(provider_keyfile(path).suri().unwrap(), "//Dave");
    }

    /// `register` writes the key of this scheme on chain and the node signs
    /// with the scheme of the same keyfile, so `register` must not select
    /// another scheme than the keyfile records. An inline SURI records no
    /// scheme: the flag applies, else sr25519.
    #[test]
    fn signing_key_scheme_is_the_keyfile_value_else_the_flag() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("provider.json");
        write_keyfile(&path, r#"{"secretPhrase": "//Dave", "keyScheme": "ecdsa"}"#);
        let key = provider_keyfile(path);
        assert_eq!(
            key.signing_key(None).unwrap(),
            ("//Dave".to_string(), KeyScheme::Ecdsa)
        );
        let err = key
            .signing_key(Some(KeyScheme::Eth))
            .unwrap_err()
            .to_string();
        assert!(err.contains("differs from --key-scheme"), "{err}");

        let key = ProviderKey {
            provider_suri: Some("//Dave".to_string()),
            provider_keyfile: None,
        };
        assert_eq!(key.signing_key(None).unwrap().1, KeyScheme::Sr25519);
        assert_eq!(
            key.signing_key(Some(KeyScheme::Eth)).unwrap().1,
            KeyScheme::Eth
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_world_readable_keyfile() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seed");
        std::fs::write(&path, "//Alice").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = resolve_secret(None, Some(&path)).unwrap_err().to_string();
        assert!(
            err.contains("insecure permissions"),
            "unexpected error: {err}"
        );
    }

    /// The printed address is the signer's account under the generic prefix.
    #[test]
    fn account_ss58_is_the_signer_account() {
        let signer = Signer::from_seed("//Alice").unwrap();
        assert_eq!(
            account_ss58(&signer),
            "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY"
        );
    }

    #[test]
    fn returns_inline_suri() {
        assert_eq!(resolve_secret(Some("//Alice"), None).unwrap(), "//Alice");
    }

    #[test]
    fn reads_and_trims_keyfile() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        writeln!(file, "  //Bob").unwrap();
        assert_eq!(resolve_secret(None, Some(file.path())).unwrap(), "//Bob");
    }

    #[test]
    fn rejects_empty_keyfile() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        writeln!(file, "   ").unwrap();
        let err = resolve_secret(None, Some(file.path()))
            .unwrap_err()
            .to_string();
        assert!(err.contains("is empty"), "unexpected error: {err}");
    }

    #[test]
    fn errors_on_missing_keyfile() {
        let path = std::env::temp_dir().join("storage-cli-resolve-suri-does-not-exist");
        let err = resolve_secret(None, Some(&path)).unwrap_err().to_string();
        assert!(
            err.contains("cannot read keyfile"),
            "unexpected error: {err}"
        );
    }

    /// A command never takes both the SURI and the keyfile flag, and without
    /// either it has no account, unless the config file supplies the keyfile.
    /// So a run never signs as an account the operator did not pick.
    #[test]
    fn key_flags_require_exactly_one_source() {
        use clap::Parser;

        #[derive(Debug, Parser)]
        struct Wrapper {
            #[command(flatten)]
            key: ProviderKey,
        }

        let parse = |args: &[&str]| Wrapper::try_parse_from([&["cmd"], args].concat());
        let none = parse(&[]).unwrap();
        assert!(none
            .key
            .suri()
            .unwrap_err()
            .to_string()
            .contains("no account"));
        assert!(parse(&["--provider-suri", "//Alice", "--provider-keyfile", "k"]).is_err());
        let wrapper = parse(&["--provider-suri", "//Alice"]).unwrap();
        assert_eq!(wrapper.key.suri().unwrap(), "//Alice");
    }
}
