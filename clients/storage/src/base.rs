// SPDX-License-Identifier: Apache-2.0

//! Base client infrastructure for connecting to the storage system.
//!
//! Provides common functionality shared across all client types:
//! - Substrate connection management
//! - HTTP client for provider nodes
//! - Error handling
//! - Utility functions

use crate::substrate::SubstrateClient;
use reqwest::Client as HttpClient;
use std::sync::Arc;
use thiserror::Error;

/// Client errors.
#[derive(Error, Debug)]
pub enum ClientError {
    /// The HTTP request did not complete: no connection, a TLS failure, or
    /// a response body that could not be read.
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),

    /// The provider answered `request` with a non-success HTTP status, for
    /// example 403 when the signer lacks the bucket role the route needs, or
    /// 404 when the provider has no such node or bucket.
    #[error("{request} failed: HTTP {status}")]
    HttpStatus {
        /// Method and route, e.g. `PUT /node`.
        request: &'static str,
        /// HTTP status code.
        status: u16,
    },

    /// A request or response body could not be encoded or decoded.
    #[error("Serialization error: {0}")]
    Serialization(String),

    /// Data from a provider does not match its hash or Merkle proof, a
    /// `/read` response is incomplete or inconsistent, or a provider
    /// signature does not verify.
    #[error("Data verification failed")]
    VerificationFailed,

    /// A provider did not answer within the timeout.
    #[error("Provider unavailable: {0}")]
    ProviderUnavailable(String),

    /// A commit got no usable signature: in every attempt the provider's
    /// commitment changed after the client read it (another writer commits
    /// to the bucket), the provider's MMR peaks did not match the base, or
    /// the result did not extend the bucket's on-chain snapshot.
    #[error(
        "No commit: in every attempt the provider's commitment changed, its MMR peaks did not match it, or the result did not extend the on-chain snapshot"
    )]
    CommitAttemptsExhausted,

    /// The chain gives no guarantee for a commitment: the provider's
    /// agreement it is under has expired or does not exist.
    #[error("Void commitment: {0}")]
    VoidCommitment(String),

    /// A commitment does not contain the bucket's on-chain snapshot, which
    /// this error contains: it has another `start_seq` or fewer leaves, so
    /// the chain gives no guarantee for it. Commit again with the snapshot as
    /// base.
    #[error("Commitment does not contain the on-chain snapshot {0:?}")]
    BaseSuperseded(storage_primitives::Commitment),

    /// A chain RPC call, storage read or transaction failed.
    #[error("Chain error: {0}")]
    Chain(String),

    /// The provider node answered `/negotiate` with a non-success status.
    /// `code` and `details` come from the node's JSON error body, and are
    /// `None` when the body is not one.
    #[error(
        "Provider rejected /negotiate with status {status}: {}",
        negotiate_reason(code, details)
    )]
    NegotiateRejected {
        status: u16,
        code: Option<String>,
        details: Option<serde_json::Value>,
    },

    /// A setting the call needs is missing or invalid, for example no
    /// signer.
    #[error("Configuration error: {0}")]
    Config(String),

    /// Reading or writing the local checkpoint state file failed.
    #[error("Storage error: {0}")]
    Storage(String),

    /// Encrypting or decrypting failed: the wrong key, tampered or
    /// truncated data, or an unknown encryption format version.
    #[error("Encryption error: {0}")]
    Encryption(String),
}

fn negotiate_reason(code: &Option<String>, details: &Option<serde_json::Value>) -> String {
    match (code, details) {
        (Some(code), Some(details)) => format!("{code} {details}"),
        (Some(code), None) => code.clone(),
        _ => "no error code".to_string(),
    }
}

/// Configuration for connecting to the storage system.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// WebSocket URL for the substrate node (e.g., "ws://localhost:2222")
    pub chain_ws_url: String,
    /// Default provider node URLs
    pub provider_urls: Vec<String>,
    /// Request timeout in seconds
    pub timeout_secs: u64,
    /// Enable automatic retries
    pub enable_retries: bool,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            chain_ws_url: "ws://localhost:2222".to_string(),
            provider_urls: vec!["http://localhost:3333".to_string()],
            timeout_secs: 30,
            enable_retries: true,
        }
    }
}

/// Base client for interacting with the storage system.
///
/// This provides common functionality for all specialized clients.
pub struct BaseClient {
    /// HTTP client for provider nodes
    pub(crate) http: HttpClient,
    /// Configuration
    pub(crate) config: ClientConfig,
    /// Substrate API client for on-chain operations
    pub(crate) chain_client: Option<Arc<SubstrateClient>>,
}

impl BaseClient {
    /// Create a new base client.
    ///
    /// Note: This does not connect to the chain. Use `connect_chain()` to establish
    /// a connection for on-chain operations.
    pub fn new(config: ClientConfig) -> Result<Self, ClientError> {
        let http = HttpClient::builder()
            .timeout(std::time::Duration::from_secs(config.timeout_secs))
            .build()
            .map_err(|e| ClientError::Config(e.to_string()))?;

        Ok(Self {
            http,
            config,
            chain_client: None,
        })
    }

    /// Connect to the substrate chain.
    ///
    /// This must be called before any on-chain operations can be performed.
    pub async fn connect_chain(&mut self) -> Result<(), ClientError> {
        let client = SubstrateClient::connect(&self.config.chain_ws_url).await?;
        self.chain_client = Some(Arc::new(client));
        Ok(())
    }

    /// Get the chain client, returning an error if not connected.
    pub(crate) fn chain(&self) -> Result<&SubstrateClient, ClientError> {
        self.chain_client
            .as_ref()
            .map(|c| c.as_ref())
            .ok_or_else(|| {
                ClientError::Config(
                    "Not connected to chain. Call connect_chain() first.".to_string(),
                )
            })
    }

    /// Set the signer for submitting extrinsics.
    ///
    /// Must be called after `connect_chain()`.
    pub fn set_signer(&mut self, signer: crate::Signer) -> Result<(), ClientError> {
        if let Some(client) = self.chain_client.as_mut() {
            let client = Arc::make_mut(client);
            *client = client.clone().with_signer(signer);
            Ok(())
        } else {
            Err(ClientError::Config(
                "Must connect to chain before setting signer".to_string(),
            ))
        }
    }

    /// Get a provider URL (round-robin or based on strategy).
    pub(crate) fn get_provider_url(&self) -> Result<&str, ClientError> {
        self.config
            .provider_urls
            .first()
            .map(|s| s.as_str())
            .ok_or_else(|| ClientError::Config("No provider URLs configured".to_string()))
    }
}

/// Chunking strategy for data upload.
#[derive(Debug, Clone, Copy)]
pub enum ChunkingStrategy {
    /// Fixed-size chunks (default: `DEFAULT_CHUNK_SIZE`). The provider stores
    /// an internal node only over chunks of `DEFAULT_CHUNK_SIZE` bytes, except
    /// a last chunk of 1 to `DEFAULT_CHUNK_SIZE` bytes: an upload of several
    /// chunks of another size fails at `PUT /node`. Use `DEFAULT_CHUNK_SIZE`.
    Fixed(usize),
    /// TODO: Content-defined chunking (not yet implemented)
    ///
    /// ContentDefined {
    ///     min_size: usize,
    ///     target_size: usize,
    ///     max_size: usize,
    /// },
    ContentDefined,
}

impl Default for ChunkingStrategy {
    fn default() -> Self {
        Self::Fixed(storage_primitives::DEFAULT_CHUNK_SIZE as usize)
    }
}

/// Result type for client operations.
pub type ClientResult<T> = Result<T, ClientError>;
