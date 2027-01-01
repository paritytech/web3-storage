// SPDX-License-Identifier: Apache-2.0

//! Keyfile reading. A keyfile contains the provider's secret: a plain seed
//! phrase or derivation path, or the JSON `storage-cli provider
//! generate-key` writes, which also records the signing scheme. Only its
//! owner may read the file.

use crate::KeyScheme;
use sp_core::crypto::{ExposeSecret, SecretString};
use std::path::Path;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonKeyfile {
    secret_phrase: String,
    key_scheme: Option<KeyScheme>,
}

/// The secret and the signing scheme [`read_keyfile`] returns.
#[derive(Debug)]
pub struct Keyfile {
    /// The seed phrase or derivation path.
    pub seed: SecretString,
    /// The scheme of the provider's signing key.
    pub key_scheme: KeyScheme,
}

/// Why a keyfile could not be read.
#[derive(Debug, thiserror::Error)]
pub enum KeyfileError {
    /// Opening or reading the file failed.
    #[error("cannot read keyfile {path}: {source}")]
    Read {
        /// The file.
        path: String,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },

    /// The file is group- or world-readable.
    #[error("keyfile {path} has insecure permissions {mode:o}; run: chmod 600 {path}")]
    InsecurePermissions {
        /// The file.
        path: String,
        /// Its permission bits.
        mode: u32,
    },

    /// The file contains only whitespace.
    #[error("keyfile {0} is empty")]
    Empty(String),

    /// The JSON keyfile is malformed, its `secretPhrase` is empty, or its
    /// `keyScheme` differs from `--key-scheme`.
    #[error("keyfile {path}: {reason}")]
    Invalid {
        /// The file.
        path: String,
        /// What is wrong with it.
        reason: String,
    },
}

/// Read the secret from `path`: the `secretPhrase` of a JSON keyfile when
/// the contents start with `{`, else a plain seed phrase or derivation path.
/// The contents are trimmed. On Unix the file must not be group- or
/// world-readable; the check runs on the open handle, so the file checked is
/// the file read.
///
/// The signing scheme is the `keyScheme` of a JSON keyfile, else
/// `key_scheme_flag` (the `--key-scheme` flag of the caller), else sr25519.
/// A flag that differs from the keyfile's `keyScheme` is an error.
pub fn read_keyfile(
    path: &Path,
    key_scheme_flag: Option<KeyScheme>,
) -> Result<Keyfile, KeyfileError> {
    use std::io::Read;

    let display = || path.display().to_string();
    let read = |source| KeyfileError::Read {
        path: display(),
        source,
    };

    let mut file = std::fs::File::open(path).map_err(read)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = file.metadata().map_err(read)?.permissions().mode();
        if mode & 0o077 != 0 {
            return Err(KeyfileError::InsecurePermissions {
                path: display(),
                mode: mode & 0o777,
            });
        }
    }
    let mut contents = String::new();
    let read_result = file.read_to_string(&mut contents);
    // Before the check of the read result, so that a failed read also clears
    // the memory on drop.
    let contents = SecretString::new(contents);
    read_result.map_err(read)?;

    let contents = contents.expose_secret().trim();
    if contents.is_empty() {
        return Err(KeyfileError::Empty(display()));
    }
    if !contents.starts_with('{') {
        return Ok(Keyfile {
            seed: SecretString::new(contents.to_string()),
            key_scheme: key_scheme_flag.unwrap_or_default(),
        });
    }
    let invalid = |reason: String| KeyfileError::Invalid {
        path: display(),
        reason,
    };
    let keyfile: JsonKeyfile = serde_json::from_str(contents)
        .map_err(|error| invalid(format!("invalid JSON keyfile: {error}")))?;
    if keyfile.secret_phrase.trim().is_empty() {
        return Err(invalid("empty secretPhrase".to_string()));
    }
    let key_scheme = match (keyfile.key_scheme, key_scheme_flag) {
        (Some(recorded), Some(flag)) if recorded != flag => {
            return Err(invalid(format!(
                "keyScheme {recorded:?} differs from --key-scheme {flag:?}"
            )))
        }
        (recorded, flag) => recorded.or(flag).unwrap_or_default(),
    };
    Ok(Keyfile {
        seed: SecretString::new(keyfile.secret_phrase),
        key_scheme,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The node and `storage-cli` read the same file, in any of three
    /// formats: the JSON `storage-cli provider generate-key` writes, the JSON
    /// `subkey generate --output-type json` prints, or a plain seed.
    #[test]
    fn reads_json_and_plain_keyfiles() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("provider.json");

        write_secret(
            &path,
            r#"{"secretPhrase": "//Bob", "ss58Address": "5abc", "ss58Prefix": 42}"#,
        );
        assert_eq!(
            read_keyfile(&path, None).unwrap().seed.expose_secret(),
            "//Bob"
        );

        write_secret(
            &path,
            r#"{"secretPhrase": "//Dave", "networkId": "substrate", "secretSeed": "0x00"}"#,
        );
        assert_eq!(
            read_keyfile(&path, None).unwrap().seed.expose_secret(),
            "//Dave"
        );

        write_secret(&path, "  //Alice\n");
        assert_eq!(
            read_keyfile(&path, None).unwrap().seed.expose_secret(),
            "//Alice"
        );
    }

    /// `register` writes the key of one scheme on chain and the node must
    /// sign with that scheme. Both programs read the scheme from the keyfile,
    /// so a `--key-scheme` that differs from the keyfile must fail. If the
    /// flag replaced the keyfile's value, one keyfile could register one key
    /// and sign with another.
    #[test]
    fn key_scheme_is_the_keyfile_value_else_the_flag_else_sr25519() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("provider.json");
        let key_scheme = |flag| read_keyfile(&path, flag).map(|keyfile| keyfile.key_scheme);

        for (value, expected) in [
            ("sr25519", KeyScheme::Sr25519),
            ("ed25519", KeyScheme::Ed25519),
            ("ecdsa", KeyScheme::Ecdsa),
            ("eth", KeyScheme::Eth),
        ] {
            write_secret(
                &path,
                &format!(r#"{{"secretPhrase": "//Bob", "keyScheme": "{value}"}}"#),
            );
            assert_eq!(key_scheme(None).unwrap(), expected);
            assert_eq!(key_scheme(Some(expected)).unwrap(), expected);
        }

        let err = key_scheme(Some(KeyScheme::Ecdsa)).unwrap_err().to_string();
        assert!(err.contains("Eth") && err.contains("Ecdsa"), "{err}");

        for contents in [r#"{"secretPhrase": "//Bob"}"#, "//Bob"] {
            write_secret(&path, contents);
            assert_eq!(key_scheme(None).unwrap(), KeyScheme::Sr25519);
            assert_eq!(key_scheme(Some(KeyScheme::Eth)).unwrap(), KeyScheme::Eth);
        }

        write_secret(&path, r#"{"secretPhrase": "//Bob", "keyScheme": "rsa"}"#);
        let err = key_scheme(None).unwrap_err().to_string();
        assert!(err.contains("rsa"), "{err}");
    }

    #[test]
    fn rejects_unreadable_empty_and_malformed_keyfiles() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seed");

        let err = read_keyfile(&path, None).unwrap_err();
        assert!(matches!(err, KeyfileError::Read { .. }), "{err}");

        // A file in another encoding, for example UTF-16, must produce the
        // read error and not the "empty" error.
        std::fs::write(&path, [0xff, 0xfe, b'/', 0, b'/', 0]).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let err = read_keyfile(&path, None).unwrap_err();
        assert!(matches!(err, KeyfileError::Read { .. }), "{err}");

        write_secret(&path, "  \n");
        let err = read_keyfile(&path, None).unwrap_err();
        assert!(matches!(err, KeyfileError::Empty(_)), "{err}");

        write_secret(&path, r#"{"secretPhrase": "  "}"#);
        let err = read_keyfile(&path, None).unwrap_err();
        assert!(err.to_string().contains("empty secretPhrase"), "{err}");

        write_secret(&path, r#"{"ss58Address": "5abc"}"#);
        let err = read_keyfile(&path, None).unwrap_err();
        assert!(err.to_string().contains("invalid JSON keyfile"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn rejects_group_or_world_readable_keyfile() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seed");
        std::fs::write(&path, "//Alice").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = read_keyfile(&path, None).unwrap_err();
        assert!(
            matches!(err, KeyfileError::InsecurePermissions { mode: 0o644, .. }),
            "{err}"
        );
        assert!(err.to_string().contains("chmod 600"), "{err}");
    }

    /// Write `contents` with the permissions `read_keyfile` requires.
    fn write_secret(path: &Path, contents: &str) {
        std::fs::write(path, contents).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }
}
