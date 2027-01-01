// SPDX-License-Identifier: Apache-2.0

//! [`BlobStore`] over the provider's HTTP API, with `storage-client`.

use crate::format::Cid;
use crate::tree::{BlobLength, BlobStore};
use crate::Result;
use storage_client::{ChunkingStrategy, StorageUserClient};
use storage_primitives::{BucketId, CommitLeaf, Commitment, MmrProof};

/// The provider's blob routes over HTTP. The client must not have encryption
/// enabled: the stored bytes would then not match the CIDs the tree computes.
/// `commit` and `commitment` need the bucket's agreement
/// ([`StorageUserClient::with_agreement`]); `commit` checks each commit
/// against the chain with it ([`StorageUserClient::commit`]).
#[async_trait::async_trait]
impl BlobStore for StorageUserClient {
    async fn put_blob(&self, bucket_id: BucketId, data: &[u8]) -> Result<Cid> {
        Ok(self
            .upload(bucket_id, data, ChunkingStrategy::default())
            .await?)
    }

    /// With [`BlobLength::AtMost`], a longer blob returns one byte more than
    /// the maximum.
    async fn get_blob(&self, bucket_id: BucketId, cid: Cid, length: BlobLength) -> Result<Vec<u8>> {
        Ok(match length {
            BlobLength::Exact(size) => self.download(bucket_id, &cid, size, 0, size).await?,
            BlobLength::AtMost(max) => self.download_at_most(bucket_id, &cid, max).await?,
        })
    }

    async fn commit(&self, bucket_id: BucketId, blobs: Vec<CommitLeaf>) -> Result<()> {
        StorageUserClient::commit(self, bucket_id, &blobs).await?;
        Ok(())
    }

    async fn commitment(&self, bucket_id: BucketId) -> Result<Option<Commitment>> {
        let commitment = self.get_commitment_if_exists(bucket_id).await?;
        Ok(commitment.map(|c| c.commitment()))
    }

    async fn mmr_proof(
        &self,
        bucket_id: BucketId,
        commitment: &Commitment,
        leaf_index: u64,
    ) -> Result<MmrProof> {
        Ok(self
            .get_mmr_proof(bucket_id, commitment, leaf_index)
            .await?)
    }
}
