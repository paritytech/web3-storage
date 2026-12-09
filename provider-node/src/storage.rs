// SPDX-License-Identifier: GPL-3.0-only

//! Open the store and format the chain-mismatch error.

use crate::cli::StorageParams;
use provider_storage::StorageBackend;
use sp_core::H256;
use std::path::Path;
use std::sync::Arc;

/// Open the store, bound to the chain with `genesis_hash`.
///
/// `committed_bytes` is what the chain lists for this provider. When no store
/// exists at --storage-path and it is above zero, this fails instead of
/// creating an empty store, unless --allow-empty-store is set.
pub(crate) fn open_storage(
    params: &StorageParams,
    genesis_hash: H256,
    committed_bytes: u64,
) -> Result<Arc<dyn StorageBackend>, Box<dyn std::error::Error>> {
    let backend = params.spec();
    if committed_bytes > 0 && !params.allow_empty_store && !backend.exists() {
        return Err(empty_store_message(committed_bytes, &params.storage_path).into());
    }
    tracing::info!("Storage backend: {backend}");
    backend
        .build(Some(genesis_hash))
        .map_err(|error| match error {
            provider_storage::Error::ChainMismatch {
                expected,
                connected,
            } => chain_mismatch_message(expected, connected, &params.storage_path).into(),
            error => error.into(),
        })
}

/// Operator message for a missing store while the chain lists committed bytes.
pub(crate) fn empty_store_message(committed_bytes: u64, storage_path: &Path) -> String {
    format!(
        "{} contains no store, but the chain lists {committed_bytes} committed bytes for this \
         provider. Point --storage-path at the provider's data, or pass --allow-empty-store \
         to start with an empty store.",
        storage_path.display()
    )
}

/// Operator message for [`provider_storage::Error::ChainMismatch`].
pub(crate) fn chain_mismatch_message(
    expected: H256,
    connected: H256,
    storage_path: &Path,
) -> String {
    format!(
        "The data in {} belongs to chain {expected:?}, but the node is connected to chain \
         {connected:?}. Connect to the chain that wrote this data, or use another \
         --storage-path.",
        storage_path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::StorageBackendKind;

    #[test]
    fn open_storage_records_matches_and_rejects_another_chain() {
        let dir = tempfile::tempdir().unwrap();
        let params = StorageParams {
            storage_backend: StorageBackendKind::RocksDb,
            storage_path: dir.path().to_path_buf(),
            allow_empty_store: false,
        };
        let expected = H256::repeat_byte(0xaa);
        let connected = H256::repeat_byte(0xbb);

        // Each call reopens the store, as a node restart does.
        open_storage(&params, expected, 0).unwrap();
        open_storage(&params, expected, 0).unwrap();
        let err = open_storage(&params, connected, 0)
            .err()
            .expect("another chain must be rejected")
            .to_string();
        assert_eq!(err, chain_mismatch_message(expected, connected, dir.path()));

        // The rejected chain did not replace the recorded one.
        open_storage(&params, expected, 0).unwrap();
    }

    #[test]
    fn open_storage_rejects_a_new_store_while_the_chain_lists_committed_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let mut params = StorageParams {
            storage_backend: StorageBackendKind::RocksDb,
            storage_path: dir.path().to_path_buf(),
            allow_empty_store: false,
        };
        let genesis = H256::repeat_byte(0xaa);

        let err = open_storage(&params, genesis, 5)
            .err()
            .expect("a new store must be rejected")
            .to_string();
        assert_eq!(err, empty_store_message(5, dir.path()));
        assert!(
            !params.spec().exists(),
            "the rejected call created no store"
        );

        // --allow-empty-store creates it; afterwards the store exists, so
        // committed bytes no longer matter.
        params.allow_empty_store = true;
        open_storage(&params, genesis, 5).unwrap();
        params.allow_empty_store = false;
        open_storage(&params, genesis, 5).unwrap();
    }
}
