// SPDX-License-Identifier: Apache-2.0

//! Storage User Client - For end users storing and retrieving data.
//!
//! This client provides high-level operations for:
//! - Uploading data with chunking and Merkle tree building
//! - Downloading data with verification
//! - Committing data to on-chain MMR
//! - Challenging providers for data integrity
//! - Monitoring storage health

use crate::base::{BaseClient, ChunkingStrategy, ClientConfig, ClientError, ClientResult};
use crate::encryption::{Cipher, EncryptionKey, XChaCha20Poly1305Cipher};
use crate::substrate::{parse_h256, SubstrateClient};
use crate::verification::{ClientVerifier, ProviderReadAccess};
use crate::Signer;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use codec::Encode;
use sp_core::H256;
use sp_runtime::AccountId32;
use std::collections::HashMap;
use std::num::NonZeroU64;
use storage_primitives::mmr::{append, bag_peaks, CommitLeaf, LEAF_VERSION};
use storage_primitives::{
    hash_children, hash_leaf, merkle_root, verify_consistency_proof, verify_merkle_proof,
    AgreementId, BucketId, Commitment, CommitmentPayload, DEFAULT_CHUNK_SIZE,
};

/// How many times [`StorageUserClient::commit`] reads the provider's
/// commitment and commits on it before it gives up. Another writer's commit
/// between the read and the commit costs one attempt.
const COMMIT_ATTEMPTS: u32 = 3;

/// What a client reads from the chain to commit to its provider on one bucket,
/// to verify the provider's signatures and to check each commit against the
/// chain. [`SubstrateClient::provider_agreement`] returns it.
#[derive(Clone)]
pub struct ProviderAgreement {
    /// `agreement_id` of the provider's primary agreement on the bucket
    /// (`StorageAgreements`).
    pub agreement_id: AgreementId,
    /// Genesis hash of the chain. The provider signs it into every
    /// commitment.
    pub genesis_hash: H256,
    /// The provider's registered `public_key` (`Providers`).
    pub provider_public_key: Vec<u8>,
    /// The provider's account.
    pub provider: AccountId32,
    /// The chain that [`StorageUserClient::commit`] checks each commit
    /// against ([`SubstrateClient::check_commit`]). With `None`, the client
    /// does not run these checks: use it only for a provider without a
    /// chain, such as a test provider.
    pub chain: Option<SubstrateClient>,
}

/// Client for storage users (end users who store/retrieve data).
pub struct StorageUserClient {
    base: BaseClient,
    verifier: ClientVerifier,
    cipher: Option<Box<dyn Cipher>>,
    auth_signer: Signer,
    /// The provider's agreement on each bucket this client commits to.
    agreements: HashMap<BucketId, ProviderAgreement>,
}

impl StorageUserClient {
    /// Create a new storage user client.
    ///
    /// `auth_signer` authenticates every bucket-scoped provider request; the
    /// provider always enforces auth, so it is mandatory.
    pub fn new(config: ClientConfig, auth_signer: Signer) -> ClientResult<Self> {
        Ok(Self {
            base: BaseClient::new(config)?,
            verifier: ClientVerifier::new(),
            cipher: None,
            auth_signer,
            agreements: HashMap::new(),
        })
    }

    /// Set the provider's agreement on `bucket_id` (builder pattern).
    /// [`Self::commit`], [`Self::get_commitment`] and
    /// [`Self::get_checkpoint_signature`] need it for the bucket they name.
    pub fn with_agreement(mut self, bucket_id: BucketId, agreement: ProviderAgreement) -> Self {
        self.agreements.insert(bucket_id, agreement);
        self
    }

    /// The agreement set for `bucket_id` with [`Self::with_agreement`].
    fn agreement(&self, bucket_id: BucketId) -> ClientResult<&ProviderAgreement> {
        self.agreements.get(&bucket_id).ok_or_else(|| {
            ClientError::Config(format!(
                "no provider agreement set for bucket {bucket_id}: call with_agreement"
            ))
        })
    }

    /// Create a storage user client that talks to one provider, with the
    /// default configuration otherwise.
    ///
    /// Trailing `/` characters of `provider_url` are removed, so
    /// `http://host:3333/` and `http://host:3333` address the same provider.
    pub fn for_provider(provider_url: &str, auth_signer: Signer) -> ClientResult<Self> {
        Self::new(
            ClientConfig {
                provider_urls: vec![provider_url.trim_end_matches('/').to_string()],
                ..Default::default()
            },
            auth_signer,
        )
    }

    /// Attach the signed `Authorization` header (`method` = upper-case HTTP verb).
    fn sign(
        &self,
        req: reqwest::RequestBuilder,
        method: &str,
        bucket_id: BucketId,
    ) -> reqwest::RequestBuilder {
        req.header(
            "Authorization",
            self.auth_signer.auth_header(method, bucket_id),
        )
    }

    /// Enable client-side encryption with a custom cipher (builder pattern).
    pub fn with_encryption(mut self, cipher: Box<dyn Cipher>) -> Self {
        self.cipher = Some(cipher);
        self
    }

    /// Enable client-side encryption with an XChaCha20-Poly1305 key (builder pattern).
    pub fn with_encryption_key(self, key: &EncryptionKey) -> Self {
        self.with_encryption(Box::new(XChaCha20Poly1305Cipher::new(key)))
    }

    /// Returns `true` if client-side encryption is enabled.
    pub fn is_encryption_enabled(&self) -> bool {
        self.cipher.is_some()
    }

    // ═════════════════════════════════════════════════════════════════════════
    // Upload Operations
    // ═════════════════════════════════════════════════════════════════════════

    /// Upload data to a provider and return the data root.
    ///
    /// This will:
    /// 1. Chunk the data according to the strategy
    /// 2. Build a Merkle tree over the chunks
    /// 3. Upload all nodes to the provider
    /// 4. Return the data root hash
    ///
    /// Returns [`ClientError::Config`] before any request if a
    /// [`ChunkingStrategy::Fixed`] size is 0 or above `DEFAULT_CHUNK_SIZE`,
    /// or if the data to upload is empty: empty data has no chunk tree.
    ///
    /// # Example
    /// ```no_run
    /// # use storage_client::{ClientConfig, Signer, StorageUserClient};
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let client = StorageUserClient::new(ClientConfig::default(), Signer::from_seed("//Alice")?)?;
    /// let data = b"Hello, decentralized world!";
    /// let data_root = client.upload(1, data, Default::default()).await?;
    /// println!("Uploaded data with root: {data_root:#x}");
    /// # Ok(())
    /// # }
    /// ```
    pub async fn upload(
        &self,
        bucket_id: BucketId,
        data: &[u8],
        strategy: ChunkingStrategy,
    ) -> ClientResult<H256> {
        // A chunk size of 0 makes `chunks()` panic, and the provider rejects a
        // chunk above `DEFAULT_CHUNK_SIZE`.
        if let ChunkingStrategy::Fixed(chunk_size) = strategy {
            if chunk_size == 0 || chunk_size > DEFAULT_CHUNK_SIZE as usize {
                return Err(ClientError::Config(format!(
                    "chunk size must be between 1 and {DEFAULT_CHUNK_SIZE} bytes, got {chunk_size}"
                )));
            }
        }

        let provider_url = self.base.get_provider_url()?;

        // Encrypt data before chunking if encryption is enabled
        let maybe_encrypted;
        let upload_data = if let Some(cipher) = &self.cipher {
            maybe_encrypted = cipher.encrypt(data)?;
            &maybe_encrypted
        } else {
            data
        };
        if upload_data.is_empty() {
            return Err(ClientError::Config(
                "empty data has no chunk tree".to_string(),
            ));
        }

        // Chunk the data
        let chunks = Self::chunk_data(upload_data, strategy);

        // Upload chunks (leaves)
        let mut chunk_hashes = Vec::with_capacity(chunks.len());
        for chunk in chunks {
            chunk_hashes.push(
                self.upload_node(provider_url, bucket_id, &Node::Chunk(chunk))
                    .await?,
            );
        }

        // Build Merkle tree bottom-up
        let data_root = self
            .build_merkle_tree(provider_url, bucket_id, &chunk_hashes)
            .await?;

        Ok(data_root)
    }

    /// Upload data to multiple providers for redundancy.
    pub async fn upload_replicated(
        &self,
        bucket_id: BucketId,
        data: &[u8],
        provider_urls: &[String],
        strategy: ChunkingStrategy,
    ) -> ClientResult<H256> {
        // Upload to first provider and get data root
        let original_provider = self.base.get_provider_url()?;

        // Temporarily override provider for first upload
        // In a real implementation, we'd manage this better
        let data_root = self.upload(bucket_id, data, strategy).await?;

        // Replicate to other providers
        for provider_url in provider_urls {
            if provider_url != original_provider {
                // In a real implementation, we'd sync from first provider to others
                // For now, we'd upload to each separately
                tracing::info!("Would replicate to {}", provider_url);
            }
        }

        Ok(data_root)
    }

    // ═════════════════════════════════════════════════════════════════════════
    // Download Operations
    // ═════════════════════════════════════════════════════════════════════════

    /// Download `offset..offset + length` of the data under `data_root`,
    /// whose stored size is `size` bytes (with encryption, the size of the
    /// encrypted data).
    ///
    /// This will:
    /// 1. Request chunks from the provider, in several `/read` requests when the
    ///    provider limits the response size
    /// 2. Verify each chunk's hash and its proof against `data_root`, at its
    ///    position in a tree of `size` bytes
    /// 3. Reassemble the data
    ///
    /// The data must use `DEFAULT_CHUNK_SIZE` chunks, as committed data does.
    /// For data of unknown size or chunk size, use [`Self::download_full`].
    /// A range of no bytes, or one that starts at or past `size`, returns no
    /// bytes without a request.
    ///
    /// # Example
    /// ```no_run
    /// # use storage_client::{ClientConfig, Signer, StorageUserClient};
    /// # use sp_core::H256;
    /// # async fn example(data_root: H256, size: u64) -> Result<(), Box<dyn std::error::Error>> {
    /// let client = StorageUserClient::new(ClientConfig::default(), Signer::from_seed("//Alice")?)?;
    /// let data = client.download(1, &data_root, size, 0, 1024).await?;
    /// println!("Downloaded {} bytes", data.len());
    /// # Ok(())
    /// # }
    /// ```
    pub async fn download(
        &self,
        bucket_id: BucketId,
        data_root: &H256,
        size: u64,
        offset: u64,
        length: u64,
    ) -> ClientResult<Vec<u8>> {
        if length == 0 || offset >= size {
            return Ok(Vec::new());
        }
        let chunk_size = u64::from(DEFAULT_CHUNK_SIZE);
        let start_chunk = offset / chunk_size;
        let end_chunk = offset.saturating_add(length).div_ceil(chunk_size);
        let mut data = self
            .read_chunks(
                bucket_id,
                data_root,
                start_chunk,
                end_chunk,
                Some(chunk_size),
                Some(size.div_ceil(chunk_size)),
            )
            .await?
            .data;

        // Trim to requested range
        let start = ((offset % chunk_size) as usize).min(data.len());
        let end = start.saturating_add(length as usize).min(data.len());
        data.truncate(end);
        data.drain(..start);

        self.decrypt(data)
    }

    /// Decrypt reassembled data if encryption is enabled.
    fn decrypt(&self, data: Vec<u8>) -> ClientResult<Vec<u8>> {
        match &self.cipher {
            Some(cipher) => cipher.decrypt(&data),
            None => Ok(data),
        }
    }

    /// Download all data under `data_root`. The caller does not need to
    /// know its size or chunk size: the client rebuilds `data_root` from
    /// the chunk hashes, so a provider that leaves out or changes chunks is
    /// detected.
    pub async fn download_full(
        &self,
        bucket_id: BucketId,
        data_root: &H256,
    ) -> ClientResult<Vec<u8>> {
        let read = self
            .read_chunks(bucket_id, data_root, 0, u64::MAX, None, None)
            .await?;
        check_root(&read, data_root)?;
        self.decrypt(read.data)
    }

    /// Download the data under `data_root` when it is at most `max` bytes,
    /// checked by rebuilding `data_root` as in [`Self::download_full`]. For
    /// longer data, returns its first `max + 1` bytes (each chunk checked
    /// against its proof), so that the caller can reject it. The data must
    /// use `DEFAULT_CHUNK_SIZE` chunks.
    pub async fn download_at_most(
        &self,
        bucket_id: BucketId,
        data_root: &H256,
        max: u64,
    ) -> ClientResult<Vec<u8>> {
        let chunk_size = u64::from(DEFAULT_CHUNK_SIZE);
        let limit = max.saturating_add(1);
        let mut read = self
            .read_chunks(
                bucket_id,
                data_root,
                0,
                limit.div_ceil(chunk_size),
                Some(chunk_size),
                None,
            )
            .await?;
        if read.hashes.len() as u64 == read.chunk_count {
            check_root(&read, data_root)?;
        }
        read.data.truncate(limit.try_into().unwrap_or(usize::MAX));
        self.decrypt(read.data)
    }

    /// Read chunks `start_chunk..end_chunk` of `data_root` in as many `/read`
    /// requests as needed, each continuing after the last returned chunk.
    /// `chunk_size` is the size of every chunk but the last; without it, the
    /// read must start at chunk 0 and takes the size from the first chunk.
    /// Fails on an incomplete or inconsistent response, another chunk size,
    /// or a chunk count other than `chunk_count`.
    async fn read_chunks(
        &self,
        bucket_id: BucketId,
        data_root: &H256,
        start_chunk: u64,
        end_chunk: u64,
        chunk_size: Option<u64>,
        chunk_count: Option<u64>,
    ) -> ClientResult<ChunkRead> {
        let mut read = ChunkRead::default();
        let mut chunk_size = chunk_size;
        // The caller's count, or the first response's.
        let mut chunk_count = chunk_count;
        let mut next = start_chunk;
        let mut end = end_chunk;
        loop {
            let size = chunk_size.unwrap_or(u64::from(DEFAULT_CHUNK_SIZE));
            let page = self
                .read_page(
                    bucket_id,
                    data_root,
                    next.saturating_mul(size),
                    end.saturating_sub(next).saturating_mul(size),
                    &mut read,
                )
                .await?;
            let count = *chunk_count.get_or_insert(page.chunk_count);
            end = end.min(count);
            // The response must continue at `next`, report the same count and
            // stay in the range.
            if page.start_chunk != next
                || page.chunk_count != count
                || page.returned > end.saturating_sub(next)
            {
                return Err(ClientError::VerificationFailed);
            }
            // Every chunk before the last one has the full chunk size.
            for (index, &len) in (next..).zip(&page.chunk_lens) {
                if index + 1 < count {
                    let full = *chunk_size.get_or_insert(len);
                    if full == 0 || len != full {
                        return Err(ClientError::VerificationFailed);
                    }
                }
            }
            next += page.returned;
            if next >= end {
                read.chunk_count = count;
                return Ok(read);
            }
            // No chunk before the end: the read is incomplete.
            if page.returned == 0 {
                return Err(ClientError::VerificationFailed);
            }
        }
    }

    /// Send one `/read` for `length` bytes from `offset`, verify each chunk's
    /// hash and proof, and append the chunk bytes and hashes to `read`.
    async fn read_page(
        &self,
        bucket_id: BucketId,
        data_root: &H256,
        offset: u64,
        length: u64,
        read: &mut ChunkRead,
    ) -> ClientResult<ReadPage> {
        let provider_url = self.base.get_provider_url()?;

        let response = self
            .base
            .http
            .get(format!("{provider_url}/read"))
            .query(&[
                ("bucket_id", bucket_id.to_string()),
                ("data_root", format!("{:#x}", data_root)),
                ("offset", offset.to_string()),
                ("length", length.to_string()),
            ])
            .send()
            .await?;

        if !response.status().is_success() {
            return Err(ClientError::HttpStatus {
                request: "GET /read",
                status: response.status().as_u16(),
            });
        }

        let read_response: ReadResponse = response.json().await?;
        let returned = read_response.chunks.len() as u64;
        let mut chunk_lens = Vec::new();
        for (index, chunk) in read_response.chunks.into_iter().enumerate() {
            let chunk_data = BASE64
                .decode(&chunk.data)
                .map_err(|e| ClientError::Serialization(e.to_string()))?;

            let hash = hash_leaf(&chunk_data);
            let proof = chunk
                .proof
                .iter()
                .map(|h| parse_h256(h))
                .collect::<ClientResult<Vec<_>>>()?;
            let chunk_index = read_response.start_chunk.saturating_add(index as u64);
            if parse_h256(&chunk.hash)? != hash
                || !verify_merkle_proof(
                    hash,
                    chunk_index,
                    read_response.chunk_count,
                    &proof,
                    data_root,
                )
            {
                return Err(ClientError::VerificationFailed);
            }
            read.hashes.push(hash);
            chunk_lens.push(chunk_data.len() as u64);
            read.data.extend_from_slice(&chunk_data);
        }
        Ok(ReadPage {
            start_chunk: read_response.start_chunk,
            chunk_count: read_response.chunk_count,
            returned,
            chunk_lens,
        })
    }

    /// Read a single node by its hash.
    ///
    /// Returns a chunk with its bytes, or an internal node with its two child
    /// hashes.
    ///
    /// # Example
    /// ```no_run
    /// # use storage_client::{ClientConfig, Signer, StorageUserClient};
    /// # use sp_core::H256;
    /// # async fn example(hash: H256) -> Result<(), Box<dyn std::error::Error>> {
    /// let client = StorageUserClient::new(ClientConfig::default(), Signer::from_seed("//Alice")?)?;
    /// if let storage_client::Node::Chunk(data) = client.read_node(1, &hash).await? {
    ///     println!("Read {} bytes", data.len());
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub async fn read_node(&self, bucket_id: BucketId, hash: &H256) -> ClientResult<Node> {
        let provider_url = self.base.get_provider_url()?;
        let hash_hex = format!("{:#x}", hash);

        let response = self
            .base
            .http
            .get(format!("{provider_url}/node"))
            .query(&[("bucket_id", bucket_id.to_string()), ("hash", hash_hex)])
            .send()
            .await?;

        if !response.status().is_success() {
            return Err(ClientError::HttpStatus {
                request: "GET /node",
                status: response.status().as_u16(),
            });
        }

        let node_response: NodeResponse = response
            .json()
            .await
            .map_err(|e| ClientError::Serialization(e.to_string()))?;

        let data = node_response
            .data
            .map(|data| {
                BASE64
                    .decode(data)
                    .map_err(|e| ClientError::Serialization(format!("Invalid base64: {e}")))
            })
            .transpose()?;
        let children = node_response
            .children
            .map(|c| {
                c.iter()
                    .map(|h| parse_h256(h))
                    .collect::<ClientResult<Vec<H256>>>()
            })
            .transpose()?;

        Node::from_wire(data, children)
    }

    /// Read a node and verify that it hashes to `hash`.
    pub async fn read_node_verified(&self, bucket_id: BucketId, hash: &H256) -> ClientResult<Node> {
        let node = self.read_node(bucket_id, hash).await?;
        if &node.hash() != hash {
            return Err(ClientError::VerificationFailed);
        }

        Ok(node)
    }

    // ═════════════════════════════════════════════════════════════════════════
    // On-Chain Operations
    // ═════════════════════════════════════════════════════════════════════════

    /// Append `leaves` to the bucket's MMR on the provider. Each leaf is a
    /// stored data root and the bytes of data under it: for an upload, the
    /// length of the uploaded data (with encryption, plus
    /// [`ENCRYPTION_OVERHEAD`](crate::ENCRYPTION_OVERHEAD)).
    ///
    /// The client reads the provider's commitment and its MMR peaks, checks
    /// the peaks against the commitment, appends the leaves and computes
    /// the resulting commitment. The provider returns only a
    /// signature. The client verifies it over its own commitment with the
    /// provider's registered key, and fails with
    /// [`ClientError::VerificationFailed`] if it does not verify.
    ///
    /// The client reads the commitment again when the provider answers
    /// `unknown_base`. When the result does not extend the bucket's on-chain
    /// snapshot, the provider answers `base_superseded`, or the chain check
    /// fails with [`ClientError::BaseSuperseded`]: the client then commits
    /// again with the snapshot as base. It fails with
    /// [`ClientError::CommitAttemptsExhausted`] when no attempt gives a
    /// commitment that passes these checks.
    ///
    /// Needs the bucket's agreement ([`Self::with_agreement`]). The client
    /// then runs the chain checks of the commit with the agreement's chain
    /// ([`SubstrateClient::check_commit`]) and fails with
    /// [`ClientError::VoidCommitment`] when the commitment is void. These
    /// checks run after the provider appended the leaves: when they fail,
    /// another commit of the same leaves appends them again. Without a chain,
    /// `base_superseded` fails with [`ClientError::HttpStatus`].
    ///
    /// # Example
    /// ```no_run
    /// # use storage_client::{ClientConfig, CommitLeaf, ProviderAgreement, Signer, StorageUserClient};
    /// # use sp_core::H256;
    /// # async fn example(agreement: ProviderAgreement, data_root: H256, data_size: u64) -> Result<(), Box<dyn std::error::Error>> {
    /// let client = StorageUserClient::new(ClientConfig::default(), Signer::from_seed("//Alice")?)?
    ///     .with_agreement(1, agreement);
    /// let commit = client.commit(1, &[CommitLeaf { data_root, data_size }]).await?;
    /// println!("Committed with MMR root: {}", commit.mmr_root);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn commit(
        &self,
        bucket_id: BucketId,
        leaves: &[CommitLeaf],
    ) -> ClientResult<CommitResponse> {
        let agreement = self.agreement(bucket_id)?;
        // `None`: commit on the provider's commitment.
        let mut snapshot = None;
        for _ in 0..COMMIT_ATTEMPTS {
            let base = match &snapshot {
                None => self.base_with_peaks(bucket_id).await?,
                Some(snapshot) => self.snapshot_with_peaks(bucket_id, *snapshot).await?,
            };
            // The peaks do not match the base. For the provider's
            // commitment, the provider committed between the two reads.
            let Some((base, peaks)) = base else {
                continue;
            };
            let committed = match self.commit_on(bucket_id, leaves, base, peaks).await? {
                CommitAttempt::Signed(committed) => committed,
                CommitAttempt::UnknownBase => {
                    snapshot = None;
                    continue;
                }
                CommitAttempt::BaseSuperseded => {
                    let chain = agreement.chain.as_ref().ok_or(ClientError::HttpStatus {
                        request: "POST /commit",
                        status: 409,
                    })?;
                    snapshot = Some(chain.snapshot(bucket_id).await?);
                    continue;
                }
            };
            let Some(chain) = &agreement.chain else {
                return Ok(committed);
            };
            match chain
                .check_commit(bucket_id, &agreement.provider, &committed)
                .await
            {
                Err(ClientError::BaseSuperseded(on_chain)) => snapshot = Some(on_chain),
                result => return result.map(|()| committed),
            }
        }
        Err(ClientError::CommitAttemptsExhausted)
    }

    /// One commit attempt on `base`, whose peaks are `peaks`.
    async fn commit_on(
        &self,
        bucket_id: BucketId,
        leaves: &[CommitLeaf],
        base: Commitment,
        mut peaks: Vec<H256>,
    ) -> ClientResult<CommitAttempt> {
        let provider_url = self.base.get_provider_url()?;
        let agreement = self.agreement(bucket_id)?;

        let mut leaf_count = base.leaf_count;
        for leaf in leaves {
            append(&mut peaks, leaf_count, &leaf.with_version(LEAF_VERSION))
                .map_err(|_| ClientError::VerificationFailed)?;
            // `leaf_count` starts at a value the provider reports.
            leaf_count = leaf_count
                .checked_add(1)
                .ok_or(ClientError::VerificationFailed)?;
        }
        let commitment = Commitment {
            mmr_root: bag_peaks(&peaks),
            start_seq: base.start_seq,
            leaf_count,
        };

        let request = CommitRequest {
            bucket_id,
            agreement_id: agreement.agreement_id,
            leaf_version: LEAF_VERSION,
            base,
            data_roots: leaves
                .iter()
                .map(|leaf| format!("{:#x}", leaf.data_root))
                .collect(),
        };
        let req = self
            .base
            .http
            .post(format!("{provider_url}/commit"))
            .json(&request);
        let response = self.sign(req, "POST", bucket_id).send().await?;

        let status = response.status();
        if !status.is_success() {
            let body: serde_json::Value = response.json().await.unwrap_or_default();
            if body["error"] == "unknown_base" {
                return Ok(CommitAttempt::UnknownBase);
            }
            if body["error"] == "base_superseded" {
                return Ok(CommitAttempt::BaseSuperseded);
            }
            return Err(ClientError::HttpStatus {
                request: "POST /commit",
                status: status.as_u16(),
            });
        }

        let SignedResponse {
            provider_signatures: [signed],
        } = response
            .json()
            .await
            .map_err(|e| ClientError::Serialization(e.to_string()))?;
        let payload = CommitmentPayload::new(
            agreement.genesis_hash,
            bucket_id,
            agreement.agreement_id,
            commitment,
        );
        if !provider_signature_verifies(
            &agreement.provider_public_key,
            &signed.signature,
            &payload.encode(),
        ) {
            return Err(ClientError::VerificationFailed);
        }

        Ok(CommitAttempt::Signed(CommitResponse {
            agreement_id: agreement.agreement_id,
            mmr_root: commitment.mmr_root,
            start_seq: commitment.start_seq,
            leaf_count,
            leaf_indices: (base.leaf_count..leaf_count).collect(),
            provider_signature: signed.signature,
        }))
    }

    /// The provider's commitment for the bucket and the peaks of its MMR.
    /// `None` when the peaks are not the peaks of that commitment: the
    /// provider committed between the two reads.
    async fn base_with_peaks(
        &self,
        bucket_id: BucketId,
    ) -> ClientResult<Option<(Commitment, Vec<H256>)>> {
        // A provider without data for the bucket has the empty MMR.
        let Some(base) = self.get_commitment_if_exists(bucket_id).await? else {
            return Ok(Some((Commitment::default(), Vec::new())));
        };
        let base = base.commitment();
        let peaks = self.mmr_peaks(bucket_id, None).await?;
        Ok(peaks_match(&base, &peaks).then_some((base, peaks)))
    }

    /// `snapshot` and the peaks of its MMR from the provider. `None` when
    /// the provider's peaks are not the peaks of `snapshot`.
    async fn snapshot_with_peaks(
        &self,
        bucket_id: BucketId,
        snapshot: Commitment,
    ) -> ClientResult<Option<(Commitment, Vec<H256>)>> {
        let peaks = match snapshot.leaf_count {
            0 => Vec::new(),
            _ => self.mmr_peaks(bucket_id, Some(&snapshot)).await?,
        };
        Ok(peaks_match(&snapshot, &peaks).then_some((snapshot, peaks)))
    }

    /// `GET /mmr_peaks`: the peaks of the MMR of `commitment`, or of the
    /// provider's current MMR.
    async fn mmr_peaks(
        &self,
        bucket_id: BucketId,
        commitment: Option<&Commitment>,
    ) -> ClientResult<Vec<H256>> {
        let provider_url = self.base.get_provider_url()?;
        let mut query = vec![("bucket_id", bucket_id.to_string())];
        if let Some(commitment) = commitment {
            query.push(("mmr_root", format!("{:#x}", commitment.mmr_root)));
            query.push(("start_seq", commitment.start_seq.to_string()));
            query.push(("leaf_count", commitment.leaf_count.to_string()));
        }
        let req = self
            .base
            .http
            .get(format!("{provider_url}/mmr_peaks"))
            .query(&query);
        let response = self.sign(req, "GET", bucket_id).send().await?;
        if !response.status().is_success() {
            return Err(ClientError::HttpStatus {
                request: "GET /mmr_peaks",
                status: response.status().as_u16(),
            });
        }
        Ok(response
            .json::<MmrPeaksResponse>()
            .await
            .map_err(|e| ClientError::Serialization(e.to_string()))?
            .peaks)
    }

    /// Get a checkpoint-compatible signature from the provider.
    ///
    /// Returns a signature over the commitment with the real `leaf_count`,
    /// suitable for the on-chain `checkpoint` extrinsic. Needs the bucket's
    /// agreement ([`Self::with_agreement`]).
    ///
    /// `prev` is the bucket's on-chain snapshot. When the provider's
    /// commitment appends to it, the response contains the proof that its
    /// MMR is a prefix of the provider's, which `checkpoint` needs. Fails
    /// with [`ClientError::VerificationFailed`] if that proof does not verify.
    pub async fn get_checkpoint_signature(
        &self,
        bucket_id: BucketId,
        prev: Option<&Commitment>,
    ) -> ClientResult<CheckpointSignatureResponse> {
        let provider_url = self.base.get_provider_url()?;
        let agreement_id = self.agreement(bucket_id)?.agreement_id;

        let mut query = vec![
            ("bucket_id", bucket_id.to_string()),
            ("agreement_id", agreement_id.0.to_string()),
        ];
        if let Some(prev) = prev {
            query.push(("prev_start_seq", prev.start_seq.to_string()));
            query.push(("prev_leaf_count", prev.leaf_count.to_string()));
        }
        let req = self
            .base
            .http
            .get(format!("{provider_url}/checkpoint-signature"))
            .query(&query);
        let response = self.sign(req, "GET", bucket_id).send().await?;

        if !response.status().is_success() {
            return Err(ClientError::HttpStatus {
                request: "GET /checkpoint-signature",
                status: response.status().as_u16(),
            });
        }

        let signed: CheckpointSignatureResponse = response
            .json()
            .await
            .map_err(|e| ClientError::Serialization(e.to_string()))?;
        if let (Some(prev), Some(proof)) = (prev, &signed.consistency_proof) {
            if !verify_consistency_proof(proof, prev, &signed.commitment()) {
                return Err(ClientError::VerificationFailed);
            }
        }
        Ok(signed)
    }

    // ═════════════════════════════════════════════════════════════════════════
    // Verification & Monitoring
    // ═════════════════════════════════════════════════════════════════════════

    /// Spot-check that the provider stores chunk `chunk_index` of
    /// `data_root` with [`ProviderReadAccess::read_chunk`]. `chunk_count`
    /// must come from the leaf's `data_size`, as `read_chunk` describes.
    ///
    /// Returns true if the check passed.
    pub async fn spot_check(
        &mut self,
        bucket_id: BucketId,
        data_root: &H256,
        chunk_index: u64,
        chunk_count: u64,
    ) -> ClientResult<bool> {
        let provider_url = self.base.get_provider_url()?.to_string();
        let start = std::time::Instant::now();
        let passed = self
            .read_chunk(bucket_id, data_root, chunk_index, chunk_count)
            .await
            .is_ok();
        self.verifier
            .record_request(&provider_url, start.elapsed(), passed);
        Ok(passed)
    }

    /// Perform multiple random spot-checks on a provider. `total_chunks` is
    /// the chunk count of `data_root`, as in [`Self::spot_check`]; committed
    /// data has at least one chunk.
    ///
    /// Returns (passed_count, failed_count).
    pub async fn spot_check_batch(
        &mut self,
        bucket_id: BucketId,
        data_root: &H256,
        num_checks: usize,
        total_chunks: NonZeroU64,
    ) -> ClientResult<(usize, usize)> {
        use rand::Rng;
        let mut rng = rand::thread_rng();
        let total_chunks = total_chunks.get();

        let mut passed = 0;
        let mut failed = 0;

        for _ in 0..num_checks {
            let chunk_index = rng.gen_range(0..total_chunks);
            if self
                .spot_check(bucket_id, data_root, chunk_index, total_chunks)
                .await?
            {
                passed += 1;
            } else {
                failed += 1;
            }
        }

        Ok((passed, failed))
    }

    /// Get provider statistics for a specific provider URL.
    pub fn get_provider_stats(
        &self,
        provider_url: &str,
    ) -> Option<&crate::verification::ProviderStats> {
        self.verifier.get_stats(provider_url)
    }

    // ═════════════════════════════════════════════════════════════════════════
    // Helper Functions
    // ═════════════════════════════════════════════════════════════════════════

    fn chunk_data(data: &[u8], strategy: ChunkingStrategy) -> Vec<Vec<u8>> {
        match strategy {
            ChunkingStrategy::Fixed(chunk_size) => {
                data.chunks(chunk_size).map(|c| c.to_vec()).collect()
            }
            ChunkingStrategy::ContentDefined => {
                // TODO: Implement content-defined chunking
                Self::chunk_data(data, ChunkingStrategy::default())
            }
        }
    }

    /// Upload `node` and return its hash. Fails with
    /// [`ClientError::VerificationFailed`] if the provider reports another
    /// hash: it did not store the node the client built.
    async fn upload_node(
        &self,
        provider_url: &str,
        bucket_id: BucketId,
        node: &Node,
    ) -> ClientResult<H256> {
        let (data, children) = match node {
            Node::Chunk(data) => (Some(BASE64.encode(data)), None),
            Node::Internal { left, right } => (
                None,
                Some(vec![format!("{:#x}", left), format!("{:#x}", right)]),
            ),
        };
        let request = UploadNodeRequest {
            bucket_id,
            data,
            children,
        };

        let req = self
            .base
            .http
            .put(format!("{provider_url}/node"))
            .json(&request);
        let response = self.sign(req, "PUT", bucket_id).send().await?;

        if !response.status().is_success() {
            return Err(ClientError::HttpStatus {
                request: "PUT /node",
                status: response.status().as_u16(),
            });
        }

        let stored: UploadNodeResponse = response
            .json()
            .await
            .map_err(|e| ClientError::Serialization(e.to_string()))?;
        if stored.hash != node.hash() {
            return Err(ClientError::VerificationFailed);
        }
        Ok(stored.hash)
    }

    async fn build_merkle_tree(
        &self,
        provider_url: &str,
        bucket_id: BucketId,
        leaf_hashes: &[H256],
    ) -> ClientResult<H256> {
        let (root, nodes) = storage_primitives::merkle_tree(leaf_hashes);
        for node in nodes {
            self.upload_node(
                provider_url,
                bucket_id,
                &Node::Internal {
                    left: node.left,
                    right: node.right,
                },
            )
            .await?;
        }

        Ok(root)
    }

    // ═════════════════════════════════════════════════════════════════════════
    // Provider Queries
    // ═════════════════════════════════════════════════════════════════════════

    /// Check the provider's health status.
    pub async fn health(&self) -> ClientResult<HealthResponse> {
        let provider_url = self.base.get_provider_url()?;
        let response = self
            .base
            .http
            .get(format!("{provider_url}/health"))
            .send()
            .await?;
        response
            .json()
            .await
            .map_err(|e| ClientError::Serialization(e.to_string()))
    }

    /// Get the current MMR commitment for a bucket from the provider. Needs
    /// the bucket's agreement ([`Self::with_agreement`]).
    pub async fn get_commitment(&self, bucket_id: BucketId) -> ClientResult<CommitmentResponse> {
        self.get_commitment_if_exists(bucket_id)
            .await?
            .ok_or(ClientError::HttpStatus {
                request: "GET /commitment",
                status: 404,
            })
    }

    /// Like [`Self::get_commitment`], but returns `None` when the provider
    /// answers 404 (it has no record of the bucket: it has received no data
    /// for it yet). A provider with no agreement on the bucket answers 403
    /// `no_agreement`; this returns an error.
    pub async fn get_commitment_if_exists(
        &self,
        bucket_id: BucketId,
    ) -> ClientResult<Option<CommitmentResponse>> {
        let provider_url = self.base.get_provider_url()?;
        let agreement_id = self.agreement(bucket_id)?.agreement_id;
        let req = self
            .base
            .http
            .get(format!("{provider_url}/commitment"))
            .query(&[
                ("bucket_id", bucket_id.to_string()),
                ("agreement_id", agreement_id.0.to_string()),
            ]);
        let response = self.sign(req, "GET", bucket_id).send().await?;

        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(ClientError::HttpStatus {
                request: "GET /commitment",
                status: status.as_u16(),
            });
        }
        response
            .json()
            .await
            .map(Some)
            .map_err(|e| ClientError::Serialization(e.to_string()))
    }

    /// Get the MMR proof of the leaf at `leaf_index`, counted from
    /// `commitment.start_seq`, in the MMR of `commitment` (`GET /mmr_proof`).
    /// The proof is not verified here: check it with
    /// [`storage_primitives::verify_mmr_proof`] against `commitment`.
    pub async fn get_mmr_proof(
        &self,
        bucket_id: BucketId,
        commitment: &storage_primitives::Commitment,
        leaf_index: u64,
    ) -> ClientResult<storage_primitives::MmrProof> {
        let provider_url = self.base.get_provider_url()?;
        let req = self
            .base
            .http
            .get(format!("{provider_url}/mmr_proof"))
            .query(&[
                ("bucket_id", bucket_id.to_string()),
                ("leaf_index", leaf_index.to_string()),
                ("mmr_root", format!("{:#x}", commitment.mmr_root)),
                ("start_seq", commitment.start_seq.to_string()),
                ("leaf_count", commitment.leaf_count.to_string()),
            ]);
        let response = self.sign(req, "GET", bucket_id).send().await?;

        if !response.status().is_success() {
            return Err(ClientError::HttpStatus {
                request: "GET /mmr_proof",
                status: response.status().as_u16(),
            });
        }
        response
            .json()
            .await
            .map_err(|e| ClientError::Serialization(e.to_string()))
    }

    /// Check which data roots (hashes) exist on the provider.
    pub async fn check_exists(
        &self,
        bucket_id: BucketId,
        hashes: Vec<H256>,
    ) -> ClientResult<ExistsResponse> {
        let provider_url = self.base.get_provider_url()?;
        let request = ExistsRequest {
            bucket_id,
            hashes: hashes.iter().map(|h| format!("{:#x}", h)).collect(),
        };
        let req = self
            .base
            .http
            .post(format!("{provider_url}/exists"))
            .json(&request);
        let response = self.sign(req, "POST", bucket_id).send().await?;

        if !response.status().is_success() {
            return Err(ClientError::HttpStatus {
                request: "POST /exists",
                status: response.status().as_u16(),
            });
        }
        response
            .json()
            .await
            .map_err(|e| ClientError::Serialization(e.to_string()))
    }
}

// Implement ProviderReadAccess for verification
#[async_trait::async_trait]
impl ProviderReadAccess for StorageUserClient {
    async fn read_chunk(
        &self,
        bucket_id: BucketId,
        data_root: &H256,
        chunk_index: u64,
        chunk_count: u64,
    ) -> Result<Vec<u8>, crate::ClientError> {
        let read = self
            .read_chunks(
                bucket_id,
                data_root,
                chunk_index,
                chunk_index.saturating_add(1),
                Some(u64::from(DEFAULT_CHUNK_SIZE)),
                Some(chunk_count),
            )
            .await?;
        if read.hashes.len() != 1 {
            return Err(ClientError::VerificationFailed);
        }
        Ok(read.data)
    }

    fn provider_url(&self) -> &str {
        self.base.get_provider_url().unwrap_or("unknown")
    }
}

// API types

/// A chunk-tree node: a chunk with its bytes, or an internal node with its two
/// child hashes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    /// Chunk bytes.
    Chunk(Vec<u8>),
    /// Child hashes of an internal node.
    Internal {
        /// Left child hash.
        left: H256,
        /// Right child hash.
        right: H256,
    },
}

impl Node {
    /// This node's hash: the chunk hash for a chunk, the hash of the two
    /// children for an internal node.
    pub fn hash(&self) -> H256 {
        match self {
            Self::Chunk(data) => hash_leaf(data),
            Self::Internal { left, right } => hash_children(*left, *right),
        }
    }

    /// Build a node from the `data` or the `children` of a `/node` response.
    /// `VerificationFailed` if the response has both or neither, or an
    /// internal node does not have exactly two children.
    fn from_wire(data: Option<Vec<u8>>, children: Option<Vec<H256>>) -> ClientResult<Self> {
        match (data, children) {
            (Some(data), None) => Ok(Self::Chunk(data)),
            (None, Some(children)) => {
                let [left, right]: [H256; 2] = children
                    .try_into()
                    .map_err(|_| ClientError::VerificationFailed)?;
                Ok(Self::Internal { left, right })
            }
            _ => Err(ClientError::VerificationFailed),
        }
    }
}

#[derive(serde::Serialize)]
struct UploadNodeRequest {
    bucket_id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    children: Option<Vec<String>>,
}

#[derive(serde::Deserialize)]
struct UploadNodeResponse {
    hash: H256,
}

#[derive(serde::Serialize)]
struct CommitRequest {
    bucket_id: u64,
    agreement_id: AgreementId,
    leaf_version: u8,
    base: Commitment,
    data_roots: Vec<String>,
}

#[derive(serde::Deserialize)]
struct MmrPeaksResponse {
    peaks: Vec<H256>,
}

/// One entry of a `provider_signatures` list. A physical provider returns
/// one entry. The responses contain `[ProviderSignature; 1]`, so a list of
/// another length fails to deserialize: this client does not support virtual
/// providers.
#[derive(Clone, Debug, serde::Deserialize)]
pub struct ProviderSignature {
    /// SS58 account of the provider that signed.
    pub signer: String,
    /// The signature over the `CommitmentPayload` of the commitment.
    #[serde(deserialize_with = "multi_signature_from_hex")]
    pub signature: sp_runtime::MultiSignature,
}

/// A response that contains only `provider_signatures`.
#[derive(serde::Deserialize)]
struct SignedResponse {
    provider_signatures: [ProviderSignature; 1],
}

/// What one commit attempt gives.
enum CommitAttempt {
    /// The provider's signature over the commitment, verified.
    Signed(CommitResponse),
    /// The provider holds no MMR for the base.
    UnknownBase,
    /// The result does not extend the bucket's on-chain snapshot.
    BaseSuperseded,
}

/// Whether `peaks` are the peaks of the MMR of `commitment`.
fn peaks_match(commitment: &Commitment, peaks: &[H256]) -> bool {
    peaks.len() as u32 == commitment.leaf_count.count_ones()
        && bag_peaks(peaks) == commitment.mmr_root
}

/// Deserialize the provider node's signature wire format — `0x`-prefixed hex
/// of a SCALE-encoded `MultiSignature` — into the typed value. Decoding at
/// the HTTP boundary means a malformed signature fails the request itself;
/// code past deserialization only ever sees valid, scheme-tagged signatures.
fn multi_signature_from_hex<'de, D>(de: D) -> Result<sp_runtime::MultiSignature, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let hex_str = <String as serde::Deserialize>::deserialize(de)?;
    crate::substrate::decode_multi_signature(&hex_str).map_err(serde::de::Error::custom)
}

/// Whether `signature` over `message` verifies with a provider's registered
/// raw `public_key`. The signature's scheme selects how the key maps to the
/// account `MultiSignature::verify` compares against, as in the pallet's
/// `expected_signer_account`.
pub fn provider_signature_verifies(
    public_key: &[u8],
    signature: &sp_runtime::MultiSignature,
    message: &[u8],
) -> bool {
    use sp_core::{ecdsa, ed25519, sr25519};
    use sp_runtime::traits::{IdentifyAccount, Verify};
    use sp_runtime::{MultiSignature, MultiSigner};

    let signer = match signature {
        MultiSignature::Sr25519(_) => {
            sr25519::Public::try_from(public_key).map(MultiSigner::Sr25519)
        }
        MultiSignature::Ed25519(_) => {
            ed25519::Public::try_from(public_key).map(MultiSigner::Ed25519)
        }
        MultiSignature::Ecdsa(_) => ecdsa::Public::try_from(public_key).map(MultiSigner::Ecdsa),
        MultiSignature::Eth(_) => ecdsa::KeccakPublic::try_from(public_key).map(MultiSigner::Eth),
    };
    signer.is_ok_and(|signer| signature.verify(message, &signer.into_account()))
}

/// Deserialize a `0x`-prefixed 32-byte hex string into an `H256`, failing the
/// request at the HTTP boundary like [`multi_signature_from_hex`].
fn h256_from_hex<'de, D>(de: D) -> Result<H256, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let hex_str = <String as serde::Deserialize>::deserialize(de)?;
    crate::substrate::parse_h256(&hex_str).map_err(serde::de::Error::custom)
}

/// Result of [`StorageUserClient::commit`]: the commitment the client
/// computed and the provider's signature over it, which the client verified.
pub struct CommitResponse {
    /// Id of the provider's agreement that `provider_signature` is under.
    /// `challenge_offchain` takes it with the signature.
    pub agreement_id: AgreementId,
    pub mmr_root: H256,
    pub start_seq: u64,
    /// Leaf count signed into the commitment; `challenge_offchain` binds the
    /// challenged leaf to it.
    pub leaf_count: u64,
    /// Leaf index of each committed root, in request order.
    pub leaf_indices: Vec<u64>,
    pub provider_signature: sp_runtime::MultiSignature,
}

#[derive(serde::Deserialize)]
struct ReadResponse {
    start_chunk: u64,
    chunk_count: u64,
    chunks: Vec<ChunkWithProof>,
}

/// Chunks read with [`StorageUserClient::read_chunks`].
#[derive(Default)]
struct ChunkRead {
    /// The chunk bytes, in order.
    data: Vec<u8>,
    /// The chunk hashes, in order.
    hashes: Vec<H256>,
    /// Chunk count of the whole data root.
    chunk_count: u64,
}

/// Fail unless `read` contains every chunk of `data_root`.
fn check_root(read: &ChunkRead, data_root: &H256) -> ClientResult<()> {
    if read.hashes.is_empty() || merkle_root(&read.hashes) != *data_root {
        return Err(ClientError::VerificationFailed);
    }
    Ok(())
}

/// Summary of one `/read` response.
struct ReadPage {
    start_chunk: u64,
    chunk_count: u64,
    returned: u64,
    /// Length of each returned chunk.
    chunk_lens: Vec<u64>,
}

#[derive(serde::Deserialize)]
struct ChunkWithProof {
    hash: String,
    data: String,
    proof: Vec<String>,
}

#[derive(serde::Deserialize)]
struct NodeResponse {
    data: Option<String>,
    children: Option<Vec<String>>,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct CheckpointSignatureResponse {
    pub bucket_id: u64,
    /// Id of the provider's agreement that the signature is under.
    /// `challenge_offchain` takes it with the signature.
    pub agreement_id: AgreementId,
    #[serde(deserialize_with = "h256_from_hex")]
    pub mmr_root: H256,
    pub start_seq: u64,
    pub leaf_count: u64,
    /// The provider's signature over this commitment.
    pub provider_signatures: [ProviderSignature; 1],
    /// Proof that the MMR of the requested snapshot is a prefix of this
    /// commitment's MMR, when this commitment appends to it.
    #[serde(default)]
    pub consistency_proof: Option<storage_primitives::MmrConsistencyProof>,
}

impl CheckpointSignatureResponse {
    /// The `(mmr_root, start_seq, leaf_count)` the provider signed.
    pub fn commitment(&self) -> Commitment {
        Commitment {
            mmr_root: self.mmr_root,
            start_seq: self.start_seq,
            leaf_count: self.leaf_count,
        }
    }
}

#[derive(serde::Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct CommitmentResponse {
    pub bucket_id: BucketId,
    /// Id of the provider's agreement that the signature is under.
    /// `challenge_offchain` takes it with the signature.
    pub agreement_id: AgreementId,
    #[serde(deserialize_with = "h256_from_hex")]
    pub mmr_root: H256,
    pub start_seq: u64,
    pub leaf_count: u64,
    /// The provider's signature over this commitment.
    pub provider_signatures: [ProviderSignature; 1],
}

impl CommitmentResponse {
    /// The `(mmr_root, start_seq, leaf_count)` the provider signed.
    pub fn commitment(&self) -> storage_primitives::Commitment {
        storage_primitives::Commitment {
            mmr_root: self.mmr_root,
            start_seq: self.start_seq,
            leaf_count: self.leaf_count,
        }
    }

    #[cfg(test)]
    pub(crate) fn new(
        bucket_id: BucketId,
        mmr_root: H256,
        start_seq: u64,
        leaf_count: u64,
        provider_signature: sp_runtime::MultiSignature,
    ) -> Self {
        Self {
            bucket_id,
            agreement_id: AgreementId::default(),
            mmr_root,
            start_seq,
            leaf_count,
            provider_signatures: [ProviderSignature {
                signer: String::new(),
                signature: provider_signature,
            }],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `provider_signature_verifies` accepts, for every scheme, a signature
    /// by the registered key over the message. It rejects another message,
    /// a key of another length and another provider's key.
    #[test]
    fn provider_signature_verifies_for_every_scheme() {
        use sp_core::{ecdsa, ed25519, sr25519, ByteArray, Pair};
        use sp_runtime::MultiSignature;

        const MSG: &[u8] = b"commitment payload";
        let sr = sr25519::Pair::from_seed(&[1; 32]);
        let ed = ed25519::Pair::from_seed(&[2; 32]);
        let ec = ecdsa::Pair::from_seed(&[3; 32]);
        let eth = ecdsa::KeccakPair::from_seed(&[4; 32]);
        let cases = [
            (
                sr.public().to_raw_vec(),
                MultiSignature::Sr25519(sr.sign(MSG)),
            ),
            (
                ed.public().to_raw_vec(),
                MultiSignature::Ed25519(ed.sign(MSG)),
            ),
            (
                ec.public().to_raw_vec(),
                MultiSignature::Ecdsa(ec.sign(MSG)),
            ),
            (
                eth.public().to_raw_vec(),
                MultiSignature::Eth(eth.sign(MSG)),
            ),
        ];
        for (key, signature) in &cases {
            assert!(provider_signature_verifies(key, signature, MSG));
            assert!(!provider_signature_verifies(key, signature, b"other"));
            assert!(!provider_signature_verifies(&key[1..], signature, MSG));
        }
        let other = sr25519::Pair::from_seed(&[9; 32]).public().to_raw_vec();
        assert!(!provider_signature_verifies(&other, &cases[0].1, MSG));
    }

    /// The `Eth` key and signature that `provider-http.test.ts` verifies in
    /// TypeScript: the key of seed `[4; 32]` over `b"commitment payload"`.
    #[test]
    fn eth_signature_is_the_vector_of_the_typescript_test() {
        use sp_core::{ecdsa, ByteArray, Pair};

        let eth = ecdsa::KeccakPair::from_seed(&[4; 32]);
        let signature = sp_runtime::MultiSignature::Eth(eth.sign(b"commitment payload"));
        assert_eq!(
            array_bytes::bytes2hex("0x", eth.public().to_raw_vec()),
            "0x03462779ad4aad39514614751a71085f2f10e1c7a593e4e030efb5b8721ce55b0b"
        );
        assert_eq!(
            array_bytes::bytes2hex("0x", signature.encode()),
            "0x03a774dfd6d82dc2932949b6e01aef0d5c084d00e24db2da7a1f2428a29b3d6d6829831437cf8cd428b0368ac4baa05236f52e68c7fb079e45bbde0fd09d4ddac700"
        );
    }

    /// Chunks of the test tree: two 5-byte chunks and a shorter last one.
    const CHUNKS: [&[u8]; 3] = [b"aaaaa", b"bbbbb", b"cc"];

    fn tree_leaves() -> Vec<H256> {
        CHUNKS.iter().map(|c| hash_leaf(c)).collect()
    }

    fn tree_root() -> H256 {
        merkle_root(&tree_leaves())
    }

    /// A `/read` response that reports `start_chunk` and `chunk_count` and
    /// holds the test tree's chunks `indices`, each with its real proof.
    fn read_body(start_chunk: u64, chunk_count: u64, indices: &[usize]) -> String {
        tree_read_body(&CHUNKS, start_chunk, chunk_count, indices)
    }

    /// [`read_body`] for the tree over `tree`.
    fn tree_read_body(
        tree: &[&[u8]],
        start_chunk: u64,
        chunk_count: u64,
        indices: &[usize],
    ) -> String {
        let leaves: Vec<H256> = tree.iter().map(|c| hash_leaf(c)).collect();
        let chunks: Vec<_> = indices
            .iter()
            .map(|&i| {
                let proof: Vec<String> = storage_primitives::build_merkle_proofs(&leaves, i..i + 1)
                    .remove(0)
                    .iter()
                    .map(|h| format!("{h:#x}"))
                    .collect();
                serde_json::json!({
                    "hash": format!("{:#x}", leaves[i]),
                    "data": BASE64.encode(tree[i]),
                    "proof": proof,
                })
            })
            .collect();
        serde_json::json!({
            "start_chunk": start_chunk,
            "chunk_count": chunk_count,
            "chunks": chunks,
        })
        .to_string()
    }

    /// Serve `/read` with `body(first chunk index)`, mapping the requested
    /// offset with the test tree's 5-byte chunks, and return the provider URL.
    async fn serve_read(body: fn(u64) -> String) -> String {
        use axum::{extract::Query, routing::get, Router};
        use std::collections::HashMap;
        let app = Router::new().route(
            "/read",
            get(move |Query(q): Query<HashMap<String, String>>| async move {
                let offset: u64 = q["offset"].parse().unwrap();
                ([("content-type", "application/json")], body(offset / 5))
            }),
        );
        serve(app).await
    }

    /// Serve `app` on a free local port and return the provider URL.
    async fn serve(app: axum::Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        url
    }

    /// A client of the provider at `url` with an agreement on bucket 1.
    fn committing_client(url: &str) -> StorageUserClient {
        StorageUserClient::for_provider(url, Signer::from_seed("//Alice").unwrap())
            .unwrap()
            .with_agreement(
                1,
                ProviderAgreement {
                    agreement_id: AgreementId(7),
                    genesis_hash: H256::zero(),
                    provider_public_key: vec![0; 32],
                    provider: AccountId32::new([0; 32]),
                    chain: None,
                },
            )
    }

    type Json = ([(&'static str, &'static str); 1], String);

    fn json(body: String) -> Json {
        ([("content-type", "application/json")], body)
    }

    /// With a snapshot, the client sends it as `prev_*` and accepts the
    /// provider's consistency proof only if it verifies against it.
    #[tokio::test]
    async fn checkpoint_signature_sends_the_snapshot_and_verifies_the_proof() {
        use axum::{extract::Query, routing::get, Router};
        use std::collections::HashMap;

        let leaves: Vec<storage_primitives::MmrLeaf> = (0..3u64)
            .map(|i| storage_primitives::MmrLeaf {
                leaf_version: LEAF_VERSION,
                data_root: H256::from_low_u64_be(i + 1),
                data_size: i + 1,
            })
            .collect();
        let snapshot = Commitment {
            mmr_root: storage_primitives::mmr::root(&leaves[..1]).unwrap(),
            start_seq: 0,
            leaf_count: 1,
        };
        let proof = storage_primitives::mmr::consistency_proof(&leaves, 1)
            .unwrap()
            .unwrap();
        let root = storage_primitives::mmr::root(&leaves).unwrap();
        let body = move |proof: &storage_primitives::MmrConsistencyProof| {
            format!(
                r#"{{"bucket_id":1,"agreement_id":7,"mmr_root":"{root:#x}","start_seq":0,"leaf_count":3,"provider_signatures":[{{"signer":"5Provider","signature":"{}"}}],"consistency_proof":{}}}"#,
                sr25519_signature_hex(),
                serde_json::to_string(proof).unwrap()
            )
        };

        let (good, bad) = (body(&proof), {
            let mut items = proof.items.clone().into_inner();
            items[0] = H256::repeat_byte(0xee);
            body(&storage_primitives::MmrConsistencyProof {
                prev_peaks: proof.prev_peaks.clone(),
                items: items.try_into().unwrap(),
            })
        });
        for (response, verifies) in [(good, true), (bad, false)] {
            let app = Router::new().route(
                "/checkpoint-signature",
                get(move |Query(q): Query<HashMap<String, String>>| async move {
                    assert_eq!(q["prev_start_seq"], "0");
                    assert_eq!(q["prev_leaf_count"], "1");
                    json(response)
                }),
            );
            let client = committing_client(&serve(app).await);
            let result = client.get_checkpoint_signature(1, Some(&snapshot)).await;
            match verifies {
                true => assert_eq!(result.unwrap().consistency_proof, Some(proof.clone())),
                false => assert!(matches!(result, Err(ClientError::VerificationFailed))),
            }
        }
    }

    /// The client rejects an upload when the provider reports another hash
    /// than the one the client computed for the node.
    #[tokio::test]
    async fn upload_rejects_another_node_hash_from_the_provider() {
        use axum::{routing::put, Router};
        let app = Router::new().route(
            "/node",
            put(|| async { json(format!(r#"{{"hash":"{:#x}"}}"#, H256::repeat_byte(9))) }),
        );
        let client = committing_client(&serve(app).await);

        let err = client
            .upload(1, b"data", ChunkingStrategy::default())
            .await
            .unwrap_err();
        assert!(
            matches!(err, ClientError::VerificationFailed),
            "got {err:?}"
        );
    }

    /// A leaf with one byte of data that no provider stores.
    fn one_byte_leaf() -> CommitLeaf {
        CommitLeaf {
            data_root: H256::repeat_byte(1),
            data_size: 1,
        }
    }

    /// Peaks that are not the peaks of the provider's commitment are not
    /// used as a base. The client reads both again and fails after
    /// `COMMIT_ATTEMPTS` reads without posting a commit.
    #[tokio::test]
    async fn commit_rejects_peaks_that_do_not_match_the_base() {
        use axum::{routing::get, Router};
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::Arc;

        let reads = Arc::new(AtomicU32::new(0));
        let counter = reads.clone();
        // The commitment has 10 leaves, so its MMR has two peaks.
        let app = Router::new()
            .route(
                "/commitment",
                get(move || {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let root = array_bytes::bytes2hex("0x", [7u8; 32]);
                    async move { json(commitment_json(&root, &sr25519_signature_hex())) }
                }),
            )
            .route(
                "/mmr_peaks",
                get(|| async { json(r#"{"peaks":[]}"#.to_string()) }),
            );
        let client = committing_client(&serve(app).await);

        let err = client.commit(1, &[one_byte_leaf()]).await.err().unwrap();
        assert!(
            matches!(err, ClientError::CommitAttemptsExhausted),
            "got {err:?}"
        );
        assert_eq!(reads.load(Ordering::SeqCst), COMMIT_ATTEMPTS);
    }

    /// Serve an empty bucket whose `/commit` answers 400 with `error`.
    /// Returns the provider URL and the number of commit requests.
    async fn serve_commit_error(
        error: &'static str,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicU32>) {
        use axum::http::StatusCode;
        use axum::{routing::get, routing::post, Router};
        use std::sync::atomic::{AtomicU32, Ordering};

        let commits = std::sync::Arc::new(AtomicU32::new(0));
        let counter = commits.clone();
        let app = Router::new()
            .route("/commitment", get(|| async { StatusCode::NOT_FOUND }))
            .route(
                "/commit",
                post(move || {
                    counter.fetch_add(1, Ordering::SeqCst);
                    async move {
                        (
                            StatusCode::BAD_REQUEST,
                            json(format!(r#"{{"error":"{error}"}}"#)),
                        )
                    }
                }),
            );
        (serve(app).await, commits)
    }

    /// `unknown_base` means another writer committed first: the client reads
    /// the base again, `COMMIT_ATTEMPTS` times in total. Any other rejection
    /// fails the commit at once.
    #[tokio::test]
    async fn commit_retries_only_on_unknown_base() {
        use std::sync::atomic::Ordering;

        let commit = |url: String| async move {
            committing_client(&url)
                .commit(1, &[one_byte_leaf()])
                .await
                .err()
                .unwrap()
        };

        let (url, commits) = serve_commit_error("unknown_base").await;
        let err = commit(url).await;
        assert!(
            matches!(err, ClientError::CommitAttemptsExhausted),
            "got {err:?}"
        );
        assert_eq!(commits.load(Ordering::SeqCst), COMMIT_ATTEMPTS);

        let (url, commits) = serve_commit_error("root_not_found").await;
        let err = commit(url).await;
        assert!(
            matches!(
                err,
                ClientError::HttpStatus {
                    request: "POST /commit",
                    status: 400
                }
            ),
            "got {err:?}"
        );
        assert_eq!(commits.load(Ordering::SeqCst), 1);

        // Without a chain the client cannot read the snapshot to commit on.
        let (url, commits) = serve_commit_error("base_superseded").await;
        let err = commit(url).await;
        assert!(
            matches!(
                err,
                ClientError::HttpStatus {
                    request: "POST /commit",
                    status: 409
                }
            ),
            "got {err:?}"
        );
        assert_eq!(commits.load(Ordering::SeqCst), 1);
    }

    /// The client reads the peaks of a snapshot with leaves from the
    /// provider, by commitment, and uses them only if they are the
    /// snapshot's.
    #[tokio::test]
    async fn snapshot_with_peaks_reads_the_peaks_of_the_snapshot() {
        use axum::extract::Query;
        use axum::{routing::get, Router};

        let leaf = one_byte_leaf().with_version(LEAF_VERSION);
        let mut peaks = Vec::new();
        append(&mut peaks, 0, &leaf).unwrap();
        let snapshot = Commitment {
            mmr_root: bag_peaks(&peaks),
            start_seq: 3,
            leaf_count: 1,
        };
        let peak = format!("{:#x}", peaks[0]);
        let app = Router::new().route(
            "/mmr_peaks",
            get(move |Query(query): Query<HashMap<String, String>>| {
                let found = query.get("leaf_count").map(String::as_str) == Some("1")
                    && query.get("start_seq").map(String::as_str) == Some("3");
                let body = if found {
                    format!(r#"{{"bucket_id":1,"mmr_root":"{peak}","peaks":["{peak}"]}}"#)
                } else {
                    r#"{"bucket_id":1,"mmr_root":"0x00","peaks":[]}"#.to_string()
                };
                async move { json(body) }
            }),
        );
        let client = committing_client(&serve(app).await);

        let read = client.snapshot_with_peaks(1, snapshot).await.unwrap();
        assert_eq!(read, Some((snapshot, peaks)));

        let other = Commitment {
            mmr_root: H256::repeat_byte(5),
            ..snapshot
        };
        assert_eq!(client.snapshot_with_peaks(1, other).await.unwrap(), None);

        // The empty snapshot needs no request.
        let empty = Commitment::empty(3);
        let read = client.snapshot_with_peaks(1, empty).await.unwrap();
        assert_eq!(read, Some((empty, Vec::new())));
    }

    async fn download_full(body: fn(u64) -> String) -> ClientResult<Vec<u8>> {
        let url = serve_read(body).await;
        let client =
            StorageUserClient::for_provider(&url, Signer::from_seed("//Alice").unwrap()).unwrap();
        client.download_full(1, &tree_root()).await
    }

    async fn assert_rejected(body: fn(u64) -> String) {
        let err = download_full(body).await.unwrap_err();
        assert!(
            matches!(err, ClientError::VerificationFailed),
            "got {err:?}"
        );
    }

    /// One chunk per response: the client continues after each one and
    /// rebuilds the root.
    #[tokio::test]
    async fn download_full_reads_one_chunk_per_response() {
        let data = download_full(|start| read_body(start, 3, &[start as usize]))
            .await
            .unwrap();
        assert_eq!(data, CHUNKS.concat());
    }

    /// A response with no chunks before the end is an incomplete read.
    #[tokio::test]
    async fn download_rejects_a_read_that_stops_before_the_chunk_count() {
        assert_rejected(|_| read_body(0, 3, &[])).await;
    }

    /// A `chunk_count` that changes between responses is inconsistent.
    #[tokio::test]
    async fn download_rejects_a_changed_chunk_count() {
        assert_rejected(|start| {
            read_body(start, if start == 0 { 3 } else { 2 }, &[start as usize])
        })
        .await;
    }

    /// A response that starts at another chunk than requested is wrong.
    #[tokio::test]
    async fn download_rejects_a_response_at_another_chunk() {
        assert_rejected(|_| read_body(1, 3, &[1])).await;
    }

    /// A chunk whose proof does not match its index is wrong.
    #[tokio::test]
    async fn download_rejects_a_chunk_at_the_wrong_index() {
        assert_rejected(|start| read_body(start, 3, &[2])).await;
    }

    /// A provider that reports fewer chunks fails the proof check.
    #[tokio::test]
    async fn download_full_rejects_a_smaller_chunk_count() {
        assert_rejected(|start| read_body(start, 2, &[start as usize])).await;
    }

    /// A provider that reports no chunks returns nothing to rebuild the root
    /// from.
    #[tokio::test]
    async fn download_full_rejects_an_empty_data_root() {
        assert_rejected(|start| read_body(start, 0, &[])).await;
    }

    async fn read_chunks(
        body: fn(u64) -> String,
        start: u64,
        end: u64,
        chunk_size: u64,
        chunk_count: Option<u64>,
    ) -> ClientResult<Vec<u8>> {
        let url = serve_read(body).await;
        let client =
            StorageUserClient::for_provider(&url, Signer::from_seed("//Alice").unwrap()).unwrap();
        let read = client
            .read_chunks(1, &tree_root(), start, end, Some(chunk_size), chunk_count)
            .await?;
        Ok(read.data)
    }

    fn assert_verification_failed(result: ClientResult<Vec<u8>>) {
        assert!(
            matches!(result, Err(ClientError::VerificationFailed)),
            "got {result:?}"
        );
    }

    /// With a known chunk count, a provider cannot pass chunk 2 as chunk 1:
    /// its proof verifies under a claimed count of 2, but the count differs.
    #[tokio::test]
    async fn read_with_a_known_count_rejects_a_chunk_at_another_position() {
        let body = |_| read_body(1, 2, &[2]);
        let without_count = read_chunks(body, 1, 2, 5, None).await;
        assert_eq!(without_count.unwrap(), CHUNKS[2], "the provider's count");
        assert_verification_failed(read_chunks(body, 1, 2, 5, Some(3)).await);
    }

    /// Results of `StorageUserClient::spot_check` and
    /// `ClientVerifier::spot_check` of `chunk_index` in the 3-chunk test tree,
    /// against a provider that answers every `/read` with `body`.
    async fn spot_checks(body: fn(u64) -> String, chunk_index: u64) -> [bool; 2] {
        let url = serve_read(body).await;
        let mut client =
            StorageUserClient::for_provider(&url, Signer::from_seed("//Alice").unwrap()).unwrap();
        let chunk_count = CHUNKS.len() as u64;
        let by_verifier = ClientVerifier::new()
            .spot_check(&client, 1, &tree_root(), chunk_index, chunk_count)
            .await
            .unwrap();
        let by_client = client
            .spot_check(1, &tree_root(), chunk_index, chunk_count)
            .await
            .unwrap();
        [by_client, by_verifier]
    }

    /// The test tree's chunks are shorter than `DEFAULT_CHUNK_SIZE`, so only
    /// its last chunk, which may be short, passes a spot check.
    #[tokio::test]
    async fn spot_check_passes_a_chunk_with_its_proof() {
        assert_eq!(
            spot_checks(|_| read_body(2, 3, &[2]), 2).await,
            [true, true]
        );
    }

    /// A provider that lost the data cannot pass by reporting fewer chunks
    /// than the leaf's data size gives and sending none.
    #[tokio::test]
    async fn spot_check_fails_a_smaller_chunk_count_with_no_chunks() {
        assert_eq!(
            spot_checks(|_| read_body(0, 0, &[]), 0).await,
            [false, false]
        );
        assert_eq!(
            spot_checks(|_| read_body(1, 1, &[]), 1).await,
            [false, false]
        );
    }

    /// A provider that lost chunk 1 cannot pass with chunk 2, whose proof
    /// also verifies at index 1 of a tree of 2 chunks.
    #[tokio::test]
    async fn spot_check_fails_another_chunk_proven_under_a_smaller_count() {
        assert_eq!(
            spot_checks(|_| read_body(1, 2, &[2]), 1).await,
            [false, false]
        );
    }

    /// A first response that reaches the last chunk must still start at the
    /// requested chunk.
    #[tokio::test]
    async fn read_rejects_a_first_response_at_another_chunk() {
        assert_verification_failed(read_chunks(|_| read_body(2, 3, &[2]), 1, 3, 5, Some(3)).await);
        assert_verification_failed(
            read_chunks(|_| read_body(0, 3, &[0, 1, 2]), 1, 3, 5, Some(3)).await,
        );
        let data = read_chunks(|start| read_body(start, 3, &[1, 2]), 1, 3, 5, Some(3)).await;
        assert_eq!(data.unwrap(), [CHUNKS[1], CHUNKS[2]].concat());
    }

    /// A range read rejects chunks of another size than the one it maps
    /// bytes with.
    #[tokio::test]
    async fn read_rejects_another_chunk_size() {
        assert_verification_failed(
            read_chunks(
                |start| read_body(start, 3, &[start as usize]),
                0,
                3,
                4,
                Some(3),
            )
            .await,
        );
    }

    /// A short chunk in the middle of a response is rejected, not only a
    /// short first chunk.
    #[tokio::test]
    async fn read_rejects_a_short_chunk_after_the_first() {
        const MIXED: [&[u8]; 3] = [b"aaaaa", b"bb", b"ccccc"];
        let url = serve_read(|_| tree_read_body(&MIXED, 0, 3, &[0, 1, 2])).await;
        let client =
            StorageUserClient::for_provider(&url, Signer::from_seed("//Alice").unwrap()).unwrap();
        let leaves: Vec<H256> = MIXED.iter().map(|c| hash_leaf(c)).collect();
        let read = client
            .read_chunks(1, &merkle_root(&leaves), 0, 3, Some(5), Some(3))
            .await
            .map(|read| read.data);
        assert_verification_failed(read);
    }

    #[test]
    fn for_provider_ignores_trailing_slashes() {
        let signer = Signer::from_seed("//Alice").unwrap();
        for url in [
            "http://host:3333",
            "http://host:3333/",
            "http://host:3333//",
        ] {
            let client = StorageUserClient::for_provider(url, signer.clone()).unwrap();
            assert_eq!(
                client.base.get_provider_url().unwrap(),
                "http://host:3333",
                "url {url}"
            );
        }
    }

    #[test]
    fn node_from_wire_takes_data_or_exactly_two_children() {
        let (left, right) = (H256::repeat_byte(1), H256::repeat_byte(2));

        assert_eq!(
            Node::from_wire(Some(vec![1, 2, 3]), None).unwrap(),
            Node::Chunk(vec![1, 2, 3])
        );
        assert_eq!(
            Node::from_wire(None, Some(vec![left, right])).unwrap(),
            Node::Internal { left, right }
        );
        for (data, children) in [
            (None, Some(vec![left])),
            (None, Some(vec![left, right, left])),
            (Some(vec![1, 2, 3]), Some(vec![left, right])),
            (None, None),
        ] {
            assert!(matches!(
                Node::from_wire(data, children),
                Err(ClientError::VerificationFailed)
            ));
        }
    }

    #[test]
    fn node_hash_is_the_chunk_hash_or_the_hash_of_the_children() {
        let (left, right) = (H256::repeat_byte(1), H256::repeat_byte(2));
        assert_eq!(Node::Chunk(vec![1, 2, 3]).hash(), hash_leaf(&[1, 2, 3]));
        assert_eq!(
            Node::Internal { left, right }.hash(),
            storage_primitives::hash_children(left, right)
        );
    }

    fn commitment_json(mmr_root: &str, signature: &str) -> String {
        commitment_json_with_signatures(
            mmr_root,
            &format!(r#"{{"signer":"5Provider","signature":"{signature}"}}"#),
        )
    }

    fn commitment_json_with_signatures(mmr_root: &str, signatures: &str) -> String {
        format!(
            r#"{{"bucket_id":1,"agreement_id":7,"mmr_root":"{mmr_root}","start_seq":5,"leaf_count":10,"provider_signatures":[{signatures}]}}"#
        )
    }

    #[test]
    fn commitment_response_rejects_a_signature_list_without_exactly_one_entry() {
        let root_hex = array_bytes::bytes2hex("0x", [7u8; 32]);
        let entry = format!(
            r#"{{"signer":"5Provider","signature":"{}"}}"#,
            sr25519_signature_hex()
        );
        for signatures in [String::new(), format!("{entry},{entry}")] {
            assert!(
                serde_json::from_str::<CommitmentResponse>(&commitment_json_with_signatures(
                    &root_hex,
                    &signatures
                ))
                .is_err()
            );
        }
    }

    fn sr25519_signature_hex() -> String {
        use codec::Encode;
        let sig = sp_runtime::MultiSignature::Sr25519(sp_core::sr25519::Signature::from([9u8; 64]));
        array_bytes::bytes2hex("0x", sig.encode())
    }

    #[test]
    fn commitment_response_deserializes_typed_root_and_signature() {
        let root_hex = array_bytes::bytes2hex("0x", [7u8; 32]);
        let resp: CommitmentResponse =
            serde_json::from_str(&commitment_json(&root_hex, &sr25519_signature_hex())).unwrap();
        assert_eq!(resp.agreement_id, AgreementId(7));
        assert_eq!(resp.mmr_root, H256::from([7u8; 32]));
        let [signed] = resp.provider_signatures;
        assert_eq!(signed.signer, "5Provider");
        assert_eq!(
            signed.signature,
            sp_runtime::MultiSignature::Sr25519(sp_core::sr25519::Signature::from([9u8; 64]))
        );
    }

    #[test]
    fn commitment_response_rejects_undecodable_signature() {
        // Not hex at all.
        let root_hex = array_bytes::bytes2hex("0x", [7u8; 32]);
        assert!(
            serde_json::from_str::<CommitmentResponse>(&commitment_json(&root_hex, "not-hex"))
                .is_err()
        );
        // 0x01 tags Sr25519, whose signature is 64 bytes — 63 must not decode.
        let truncated = array_bytes::bytes2hex("0x", [[1u8].as_slice(), &[9u8; 63]].concat());
        assert!(
            serde_json::from_str::<CommitmentResponse>(&commitment_json(&root_hex, &truncated))
                .is_err(),
            "a truncated signature must fail at the wire, not downstream"
        );
        // Trailing bytes past a well-formed signature must be refused too,
        // not silently ignored — the JS SDK rejects the same value.
        let overlong = array_bytes::bytes2hex("0x", [[1u8].as_slice(), &[9u8; 65]].concat());
        assert!(
            serde_json::from_str::<CommitmentResponse>(&commitment_json(&root_hex, &overlong))
                .is_err(),
            "trailing bytes must not be silently truncated"
        );
    }

    #[test]
    fn commitment_response_rejects_unparsable_root() {
        assert!(serde_json::from_str::<CommitmentResponse>(&commitment_json(
            "0xnot-a-root",
            &sr25519_signature_hex()
        ))
        .is_err());
    }
}

#[derive(serde::Deserialize)]
pub struct ExistsResponse {
    pub exists: Vec<String>,
    pub missing: Vec<String>,
}

#[derive(serde::Serialize)]
struct ExistsRequest {
    bucket_id: BucketId,
    hashes: Vec<String>,
}
