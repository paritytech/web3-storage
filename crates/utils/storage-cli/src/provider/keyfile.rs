// SPDX-License-Identifier: Apache-2.0

//! Keyfile generation: a BIP39 mnemonic, written as JSON to a file only its
//! owner can read. Reading is [`provider_types::read_keyfile`].

use std::path::Path;

/// Word count of a generated mnemonic when the caller does not choose one.
///
/// 12 words (128 bits of entropy) is what `sp_core::Pair::generate_with_phrase`
/// and `subkey generate` produce, so a generated keyfile matches what
/// operators of other Substrate tools expect.
pub const DEFAULT_MNEMONIC_WORDS: usize = 12;

/// Word counts BIP39 defines, in ascending order.
pub const MNEMONIC_WORD_COUNTS: [usize; 5] = [12, 15, 18, 21, 24];

/// Why a keyfile could not be generated or written.
#[derive(Debug, thiserror::Error)]
pub enum KeyfileWriteError {
    /// The requested word count is not one of [`MNEMONIC_WORD_COUNTS`].
    #[error("invalid mnemonic word count {0}: BIP39 defines 12, 15, 18, 21 or 24")]
    WordCount(usize),

    /// The mnemonic library failed for another reason.
    #[error("mnemonic generation failed: {0}")]
    Mnemonic(String),

    /// The target file exists. It is never overwritten: it may contain the
    /// only copy of a registered provider's secret.
    #[error("keyfile {0} exists; choose another path or remove it first")]
    Exists(String),

    /// Creating or writing the file failed.
    #[error("cannot write keyfile {path}: {source}")]
    Io {
        /// The target path.
        path: String,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
}

/// A new BIP39 English mnemonic of `words` words from the operating
/// system's randomness: the same `bip39::Mnemonic::generate` call
/// `sp_core::Pair::generate_with_phrase` and `subkey generate` make.
pub fn generate_mnemonic(words: usize) -> Result<String, KeyfileWriteError> {
    bip39::Mnemonic::generate(words)
        .map(|mnemonic| mnemonic.to_string())
        .map_err(|e| match e {
            bip39::Error::BadWordCount(count) => KeyfileWriteError::WordCount(count),
            other => KeyfileWriteError::Mnemonic(other.to_string()),
        })
}

/// Write `contents` and a newline to `path`, which must not exist. On Unix
/// the file is created with mode 0600, the permission the node's `--keyfile`
/// check requires. A file whose write failed is removed again, so a retry
/// does not see a half-written file as an existing secret.
pub fn write_keyfile(path: &Path, contents: &str) -> Result<(), KeyfileWriteError> {
    use std::io::Write;

    let io = |source| KeyfileWriteError::Io {
        path: path.display().to_string(),
        source,
    };

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            KeyfileWriteError::Exists(path.display().to_string())
        } else {
            io(e)
        }
    })?;
    let written = file
        .write_all(contents.as_bytes())
        .and_then(|()| file.write_all(b"\n"))
        .and_then(|()| file.sync_all());
    if written.is_err() {
        // Best effort: the write error is the one to report.
        let _ = std::fs::remove_file(path);
    }
    written.map_err(io)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_mnemonics_of_every_bip39_length() {
        for words in MNEMONIC_WORD_COUNTS {
            let mnemonic = generate_mnemonic(words).unwrap();
            assert_eq!(mnemonic.split(' ').count(), words);
            bip39::Mnemonic::parse_in(bip39::Language::English, &mnemonic).unwrap();
        }
        assert_ne!(
            generate_mnemonic(12).unwrap(),
            generate_mnemonic(12).unwrap()
        );
    }

    #[test]
    fn rejects_other_word_counts() {
        for words in [0, 6, 13, 25] {
            assert!(matches!(
                generate_mnemonic(words),
                Err(KeyfileWriteError::WordCount(w)) if w == words
            ));
        }
    }

    #[test]
    fn writes_owner_only_file_and_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("provider.json");

        write_keyfile(&path, "first").unwrap();
        let contents = std::fs::read_to_string(&path).unwrap();
        assert_eq!(contents, "first\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "mode {mode:o}");
        }

        let err = write_keyfile(&path, "second").unwrap_err();
        assert!(matches!(err, KeyfileWriteError::Exists(_)), "{err}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            contents,
            "existing keyfile must be untouched"
        );
    }

    #[test]
    fn reports_unwritable_path() {
        let err = write_keyfile(Path::new("/nonexistent-dir/provider.json"), "first").unwrap_err();
        assert!(matches!(err, KeyfileWriteError::Io { .. }), "{err}");
    }
}
