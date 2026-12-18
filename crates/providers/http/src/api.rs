// SPDX-License-Identifier: Apache-2.0

//! HTTP API handlers for the provider node.

use crate::auth::{
    require_agreement, require_bucket, require_bucket_and_primary_agreement,
    require_primary_agreement, require_role,
};
use crate::error::Error;
use crate::negotiate::{self, AgreementTermsOf, NegotiateRequest, SignedTerms};
use crate::server::TrustedProxies;
use crate::types::*;
use crate::ProviderState;
use axum::{
    body::{Body, HttpBody},
    extract::{ConnectInfo, MatchedPath, Query, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{from_fn, from_fn_with_state, Next},
    response::Response,
    routing::{get, post},
    Extension, Json, Router,
};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use provider_auth::LocalBucketAgreement;
use provider_storage::ChunkTreeNode;
use provider_types::SigningRefused;
use sp_core::H256;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use storage_primitives::{AgreementTerms, BucketId, Commitment, Role};
use tokio_rate_limit::{algorithm::TokenBucket, RateLimiter};
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::trace::TraceLayer;

/// Sustained `/negotiate` requests allowed per-IP / second (token refill rate).
const NEGOTIATE_RATE_LIMIT_PER_SEC: u64 = 5;
/// Per-IP token-bucket capacity: a single client may burst up to this many
/// `/negotiate` requests before being throttled to the refill rate.
const NEGOTIATE_RATE_LIMIT_BURST: u64 = 16;
/// Drop a per-IP bucket idle this long (longer than a full refill).
const NEGOTIATE_RATE_LIMIT_IDLE_TTL: Duration = Duration::from_secs(60);

/// Largest request body the node reads. The largest valid body is one
/// `PUT /node` with a `DEFAULT_CHUNK_SIZE` chunk in base64 (4/3 of the chunk
/// size); the rest is headroom for the hash lists of `/commit`, `/exists` and
/// `/fetch_nodes`.
const MAX_REQUEST_BODY: usize = 4 * storage_primitives::DEFAULT_CHUNK_SIZE as usize;

/// Time a client has to send a whole request body.
const BODY_READ_TIMEOUT: Duration = Duration::from_secs(60);

/// `status` value of `GET /health` and `GET /info`.
const HEALTHY: &str = "healthy";

/// Read the request body before the handler runs: at most
/// [`MAX_REQUEST_BODY`] bytes within [`BODY_READ_TIMEOUT`], so a slow client
/// cannot hold its connection.
async fn read_body(request: Request, next: Next) -> Result<Response, StatusCode> {
    if request.body().is_end_stream() {
        return Ok(next.run(request).await);
    }
    let (parts, body) = request.into_parts();
    let bytes = tokio::time::timeout(
        BODY_READ_TIMEOUT,
        axum::body::to_bytes(body, MAX_REQUEST_BODY),
    )
    .await
    .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
    .map_err(|error| {
        if error.into_inner().is::<http_body_util::LengthLimitError>() {
            StatusCode::PAYLOAD_TOO_LARGE
        } else {
            StatusCode::BAD_REQUEST
        }
    })?;
    Ok(next
        .run(Request::from_parts(parts, Body::from(bytes)))
        .await)
}

/// `/negotiate` with a per-IP rate limit. A caller needs no authentication
/// and the provider signs the terms of every valid request, so without the
/// limit one client could request signatures at any rate.
///
/// The rate limit runs before [`read_body`]: the node does not read the body
/// of a request over the limit.
fn routes_negotiate_with_rate_limit() -> Router<Arc<ProviderState>> {
    let limiter = Arc::new(RateLimiter::from_algorithm(TokenBucket::with_ttl(
        NEGOTIATE_RATE_LIMIT_BURST,
        NEGOTIATE_RATE_LIMIT_PER_SEC,
        NEGOTIATE_RATE_LIMIT_IDLE_TTL,
    )));
    // Layers on the route, not on the router: router layers also apply to
    // paths that no route matches. The layer added last runs first.
    Router::new().route(
        "/negotiate",
        post(negotiate_terms)
            .layer(from_fn(read_body))
            .layer(from_fn_with_state(limiter, rate_limit_by_ip_middleware)),
    )
}

/// Every other route. [`read_body`] applies to each of them and to paths that
/// no route matches.
fn routes_without_rate_limit() -> Router<Arc<ProviderState>> {
    Router::new()
        // Health and info
        .route("/health", get(health))
        .route("/info", get(info))
        // Node operations
        .route("/node", get(get_node).put(upload_node))
        .route("/exists", post(check_exists))
        // Commit and read
        .route("/commit", post(commit))
        .route("/read", get(read_chunks))
        // Commitment and proofs
        .route("/commitment", get(get_commitment))
        .route("/checkpoint-signature", get(get_checkpoint_signature))
        .route("/mmr_proof", get(get_mmr_proof))
        .route("/chunk_proof", get(get_chunk_proof))
        // Bucket operations
        .route("/delete", post(delete_data))
        // Replica sync
        .route("/mmr_peaks", get(get_mmr_peaks))
        .route("/fetch_nodes", post(fetch_nodes))
        // Replica sync status
        .route("/replica/historical_roots", get(get_historical_roots))
        .route("/replica/sync_status", get(get_replica_sync_status))
        .layer(from_fn(read_body))
}

/// Create the API router with all endpoints.
///
/// `cors_allowed_origins` lists the browser origins allowed via CORS. `None`
/// or an empty list keeps the permissive policy.
///
/// `/negotiate` works only when [`crate::server::serve`] serves the router.
pub fn create_router(state: Arc<ProviderState>, cors_allowed_origins: Option<&[String]>) -> Router {
    // Restrict CORS to the configured origins, or stay permissive when unset.
    let cors = match cors_allowed_origins {
        Some(origins) if !origins.is_empty() => {
            let allow_origin = if origins.iter().any(|o| o == "*") {
                AllowOrigin::any()
            } else {
                let allowed: Vec<axum::http::HeaderValue> =
                    origins.iter().filter_map(|o| o.parse().ok()).collect();
                AllowOrigin::list(allowed)
            };
            CorsLayer::new()
                .allow_origin(allow_origin)
                // Only the verbs and request headers the API actually serves.
                .allow_methods([
                    axum::http::Method::GET,
                    axum::http::Method::PUT,
                    axum::http::Method::POST,
                ])
                .allow_headers([
                    axum::http::header::AUTHORIZATION,
                    axum::http::header::CONTENT_TYPE,
                ])
        }
        _ => CorsLayer::permissive(),
    };

    // `routes_without_rate_limit` is merged last, so `read_body` also
    // applies to paths that no route matches (test:
    // `unmatched_paths_do_not_use_the_negotiate_rate_limit`).
    routes_negotiate_with_rate_limit()
        .merge(routes_without_rate_limit())
        // Log the route template, not the URI: query strings carry content
        // hashes that act as read capabilities.
        .layer(
            TraceLayer::new_for_http().make_span_with(|request: &Request| {
                let route = request
                    .extensions()
                    .get::<MatchedPath>()
                    .map_or("unmatched", MatchedPath::as_str);
                tracing::debug_span!("request", method = %request.method(), route)
            }),
        )
        .layer(cors)
        // Last layer, so latency includes the body limit, tracing and CORS.
        .layer(from_fn_with_state(
            state.clone(),
            crate::metrics::track_http_metrics,
        ))
        .with_state(state)
}

/// The client's IP. When `peer` is a trusted proxy, this is the last
/// `X-Forwarded-For` entry that is not a trusted proxy: each proxy appends
/// the address it saw, and the client writes the entries before those.
/// Falls back to `peer` on an entry that [`forwarded_ip`] cannot read.
fn client_ip(peer: IpAddr, headers: &HeaderMap, trusted_proxies: &TrustedProxies) -> IpAddr {
    let peer = peer.to_canonical();
    if !trusted_proxies.contains(peer) {
        return peer;
    }
    // Lossy: a client can write bytes that are not UTF-8 into its part of
    // the header. The entries that the proxies appended must stay readable.
    let values: Vec<_> = headers
        .get_all("x-forwarded-for")
        .iter()
        .map(|value| String::from_utf8_lossy(value.as_bytes()))
        .collect();
    let entries = values.iter().flat_map(|value| value.split(','));
    for entry in entries.rev() {
        let Some(ip) = forwarded_ip(entry) else {
            return peer;
        };
        let ip = ip.to_canonical();
        if !trusted_proxies.contains(ip) {
            return ip;
        }
    }
    peer
}

/// The IP address of one `X-Forwarded-For` entry. Some proxies write the
/// entry as `ip:port`, or an IPv6 address as `[ip]`.
fn forwarded_ip(entry: &str) -> Option<IpAddr> {
    let entry = entry.trim();
    let unbracketed = entry
        .strip_prefix('[')
        .and_then(|entry| entry.strip_suffix(']'))
        .unwrap_or(entry);
    unbracketed
        .parse()
        .or_else(|_| entry.parse::<SocketAddr>().map(|address| address.ip()))
        .ok()
}

/// Rate-limit key of `ip`; see [`crate::server::client_key`].
fn rate_limit_key(ip: IpAddr) -> String {
    crate::server::client_key(ip).to_string()
}

async fn rate_limit_by_ip_middleware(
    State(limiter): State<Arc<RateLimiter>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Extension(trusted_proxies): Extension<TrustedProxies>,
    request: Request,
    next: Next,
) -> Result<Response, Error> {
    let ip = rate_limit_key(client_ip(addr.ip(), request.headers(), &trusted_proxies));
    match limiter.check(&ip).await {
        Ok(decision) if decision.permitted => Ok(next.run(request).await),
        Ok(_) => Err(Error::RateLimited),
        // Fail closed: a limiter-internal error rejects the request rather than
        // letting unbounded traffic through, which could overwhelm the node and
        // hide detail error from client.
        Err(err) => {
            tracing::warn!("rate limiter error for {ip}: {err}; rejecting request");
            Err(Error::RateLimiterFailed(err.to_string()))
        }
    }
}

/// Store an uploaded `node` in `bucket_id` under the quota of `agreement`,
/// this node's agreement on it. Returns the node's hash.
async fn store_uploaded_node(
    state: &ProviderState,
    bucket_id: BucketId,
    node: ChunkTreeNode,
    agreement: &LocalBucketAgreement,
) -> Result<H256, Error> {
    // Applied on every upload, so a top-up takes effect.
    let max_bytes = agreement.max_bytes;
    let size = node.size();
    let hash = node.hash();
    state
        .blocking_storage(move |storage| {
            storage.init_bucket_or_set_quota(bucket_id, max_bytes)?;
            storage.store_node(bucket_id, hash, node)
        })
        .await??;
    state.count_upload_bytes(size);
    Ok(hash)
}

// ─────────────────────────────────────────────────────────────────────────────
// Health and Info
// ─────────────────────────────────────────────────────────────────────────────

async fn health(State(state): State<Arc<ProviderState>>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: HEALTHY.to_string(),
        version: state.version.to_string(),
    })
}

async fn info(State(state): State<Arc<ProviderState>>) -> Json<InfoResponse> {
    let provider_registration_info = state.chain_state.provider_info.read().clone();

    Json(InfoResponse {
        status: HEALTHY.to_string(),
        version: state.version.to_string(),
        leaf_versions: storage_primitives::SUPPORTED_LEAF_VERSIONS.to_vec(),
        provider_id: state.provider_id.clone(),
        readiness: ProviderReadiness {
            signing_configured: state.signer.is_some(),
            provider_info_loaded: provider_registration_info.is_some(),
        },
        provider_registration_info,
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// Node Operations
// ─────────────────────────────────────────────────────────────────────────────

#[derive(serde::Deserialize)]
struct GetNodeQuery {
    bucket_id: BucketId,
    hash: String,
}

async fn get_node(
    State(state): State<Arc<ProviderState>>,
    Query(query): Query<GetNodeQuery>,
) -> Result<Json<DownloadNodeResponse>, Error> {
    let hash = decode_hash(&query.hash)?;
    require_bucket(&state, query.bucket_id, Role::Reader).await?;

    let node = state
        .blocking_storage(move |storage| storage.get_node(&hash))
        .await??
        .ok_or(provider_storage::Error::NodeNotFound(hash))?;
    state.count_download_bytes(node.size());

    Ok(Json(DownloadNodeResponse::new(hash, &node)))
}

async fn upload_node(
    State(state): State<Arc<ProviderState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<UploadNodeRequest>,
) -> Result<Json<UploadNodeResponse>, Error> {
    require_role(&state, &headers, "PUT", request.bucket_id, Role::Writer).await?;
    let agreement = require_agreement(&state, request.bucket_id, Role::Writer).await?;

    let data = request
        .data
        .map(|data| {
            BASE64
                .decode(data)
                .map_err(|e| Error::decode("node data", e))
        })
        .transpose()?;
    let children = request
        .children
        .map(|c| {
            c.iter()
                .map(|h| decode_hash(h))
                .collect::<Result<Vec<_>, Error>>()
        })
        .transpose()?;
    let node = ChunkTreeNode::from_wire(data, children)?;

    let hash = store_uploaded_node(&state, request.bucket_id, node, &agreement).await?;

    Ok(Json(UploadNodeResponse { hash }))
}

async fn check_exists(
    State(state): State<Arc<ProviderState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<ExistsRequest>,
) -> Result<Json<ExistsResponse>, Error> {
    require_role(&state, &headers, "POST", request.bucket_id, Role::Reader).await?;
    require_agreement(&state, request.bucket_id, Role::Reader).await?;

    let hashes: Vec<H256> = request
        .hashes
        .iter()
        .map(|h| decode_hash(h))
        .collect::<Result<Vec<_>, Error>>()?;

    let bucket_id = request.bucket_id;
    let (exists, missing) = state
        .blocking_storage(move |storage| storage.check_exists(bucket_id, &hashes))
        .await??;

    Ok(Json(ExistsResponse { exists, missing }))
}

// ─────────────────────────────────────────────────────────────────────────────
// Commit and Read
// ─────────────────────────────────────────────────────────────────────────────

async fn commit(
    State(state): State<Arc<ProviderState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<CommitRequest>,
) -> Result<Json<CommitResponse>, Error> {
    let CommitRequest {
        bucket_id,
        agreement_id,
        leaf_version,
        base,
        data_roots,
    } = request;
    require_role(&state, &headers, "POST", bucket_id, Role::Writer).await?;
    require_primary_agreement(&state, bucket_id, agreement_id).await?;
    let snapshot = state.auth.snapshot(bucket_id).await?;

    if !storage_primitives::SUPPORTED_LEAF_VERSIONS.contains(&leaf_version) {
        return Err(Error::UnsupportedLeafVersion(leaf_version));
    }
    let data_roots: Vec<H256> = data_roots
        .iter()
        .map(|h| decode_hash(h))
        .collect::<Result<Vec<_>, Error>>()?;

    let commitment = state
        .blocking_storage(move |storage| {
            storage.commit(bucket_id, &base, leaf_version, data_roots, &snapshot)
        })
        .await??;

    Ok(Json(CommitResponse {
        provider_signatures: state.sign_commitment(bucket_id, agreement_id, commitment)?,
    }))
}

async fn read_chunks(
    State(state): State<Arc<ProviderState>>,
    Query(query): Query<ReadQuery>,
) -> Result<Json<ReadResponse>, Error> {
    let data_root = decode_hash(&query.data_root)?;
    require_bucket(&state, query.bucket_id, Role::Reader).await?;

    let (offset, length, limits) = (query.offset, query.length, state.read_limits);
    let read = state
        .blocking_storage(move |storage| {
            storage.read_range(
                data_root,
                offset,
                length,
                limits.max_chunks,
                limits.max_bytes,
            )
        })
        .await??;
    state.count_download_bytes(
        read.chunks
            .iter()
            .map(|(_, data, _)| data.len() as u64)
            .sum(),
    );
    let chunks = read
        .chunks
        .into_iter()
        .map(|(hash, data, proof)| ChunkWithProof {
            hash,
            data: BASE64.encode(&data),
            proof,
        })
        .collect();

    Ok(Json(ReadResponse {
        start_chunk: read.start_chunk,
        chunk_count: read.chunk_count,
        chunks,
    }))
}

// ─────────────────────────────────────────────────────────────────────────────
// Commitment and Proofs
// ─────────────────────────────────────────────────────────────────────────────

async fn get_commitment(
    State(state): State<Arc<ProviderState>>,
    headers: axum::http::HeaderMap,
    Query(query): Query<CommitmentQuery>,
) -> Result<Json<CommitmentResponse>, Error> {
    require_role(&state, &headers, "GET", query.bucket_id, Role::Reader).await?;

    let (bucket, agreement) =
        require_bucket_and_primary_agreement(&state, query.bucket_id, query.agreement_id).await?;

    let provider_signatures =
        state.sign_commitment(query.bucket_id, agreement.agreement_id, bucket.commitment())?;

    Ok(Json(CommitmentResponse {
        bucket_id: query.bucket_id,
        agreement_id: agreement.agreement_id,
        mmr_root: bucket.mmr_root,
        start_seq: bucket.start_seq,
        leaf_count: bucket.leaf_count,
        provider_signatures,
    }))
}

/// Return a signature over the bucket's current commitment, for the on-chain
/// `checkpoint` extrinsic. With the snapshot in `prev_*`, also the proof
/// that the snapshot's MMR is a prefix of the commitment's MMR, when the
/// snapshot has the same `start_seq` and fewer leaves.
async fn get_checkpoint_signature(
    State(state): State<Arc<ProviderState>>,
    headers: axum::http::HeaderMap,
    Query(query): Query<CheckpointSignatureQuery>,
) -> Result<Json<CheckpointSignatureResponse>, Error> {
    require_role(&state, &headers, "GET", query.bucket_id, Role::Reader).await?;

    let prev = match (query.prev_start_seq, query.prev_leaf_count) {
        (Some(start_seq), Some(leaf_count)) => Some((start_seq, leaf_count)),
        (None, None) => None,
        _ => {
            return Err(Error::Decode {
                what: "GET /checkpoint-signature query",
                reason: "prev_start_seq and prev_leaf_count must be given together".to_string(),
            })
        }
    };

    let (_, agreement) =
        require_bucket_and_primary_agreement(&state, query.bucket_id, query.agreement_id).await?;

    // One read for the commitment and the proof, so the proof is for the
    // commitment the node signs.
    let bucket_id = query.bucket_id;
    let prev_leaf_count = prev.map_or(0, |(_, leaf_count)| leaf_count);
    let (commitment, proof) = state
        .blocking_storage(move |storage| {
            storage.commitment_with_consistency_proof(bucket_id, prev_leaf_count)
        })
        .await??;

    let consistency_proof = match prev {
        None => None,
        Some((prev_start_seq, prev_leaf_count)) => {
            let ahead = prev_start_seq > commitment.start_seq
                || (prev_start_seq == commitment.start_seq
                    && prev_leaf_count > commitment.leaf_count);
            if ahead {
                return Err(Error::PrevOutOfRange {
                    prev_start_seq,
                    prev_leaf_count,
                    start_seq: commitment.start_seq,
                    leaf_count: commitment.leaf_count,
                });
            }
            proof.filter(|_| prev_start_seq == commitment.start_seq)
        }
    };

    let provider_signatures =
        state.sign_commitment(query.bucket_id, agreement.agreement_id, commitment)?;

    Ok(Json(CheckpointSignatureResponse {
        bucket_id: query.bucket_id,
        agreement_id: agreement.agreement_id,
        mmr_root: commitment.mmr_root,
        start_seq: commitment.start_seq,
        leaf_count: commitment.leaf_count,
        provider_signatures,
        consistency_proof,
    }))
}

async fn get_mmr_proof(
    State(state): State<Arc<ProviderState>>,
    headers: axum::http::HeaderMap,
    Query(query): Query<MmrProofQuery>,
) -> Result<Json<storage_primitives::MmrProof>, Error> {
    require_role(&state, &headers, "GET", query.bucket_id, Role::Reader).await?;
    require_agreement(&state, query.bucket_id, Role::Reader).await?;

    let MmrProofQuery {
        bucket_id,
        leaf_index,
        mmr_root,
        start_seq,
        leaf_count,
    } = query;
    let commitment = Commitment {
        mmr_root,
        start_seq,
        leaf_count,
    };
    let mmr_proof = state
        .blocking_storage(move |storage| {
            storage.get_mmr_proof_for_commitment(bucket_id, &commitment, leaf_index)
        })
        .await??;

    Ok(Json(mmr_proof))
}

async fn get_chunk_proof(
    State(state): State<Arc<ProviderState>>,
    Query(query): Query<ChunkProofQuery>,
) -> Result<Json<ChunkProofResponse>, Error> {
    let data_root = decode_hash(&query.data_root)?;
    require_bucket(&state, query.bucket_id, Role::Reader).await?;

    let chunk_index = query.chunk_index;
    let (chunk_data, proof) = state
        .blocking_storage(move |storage| storage.get_chunk_at_index(data_root, chunk_index))
        .await??;
    let chunk_hash = storage_primitives::hash_leaf(&chunk_data);

    Ok(Json(ChunkProofResponse {
        chunk_hash,
        chunk_data: Some(BASE64.encode(&chunk_data)),
        proof,
    }))
}

// ─────────────────────────────────────────────────────────────────────────────
// Bucket Operations
// ─────────────────────────────────────────────────────────────────────────────

async fn delete_data(
    State(state): State<Arc<ProviderState>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<DeleteRequest>,
) -> Result<Json<DeleteResponse>, Error> {
    // Admin-only: this prune rewrites the MMR (drops every leaf below
    // `new_start_seq`) and so changes the commitment, unlike the Writer-level
    // node uploads and commits.
    require_role(&state, &headers, "POST", request.bucket_id, Role::Admin).await?;
    let agreement =
        require_primary_agreement(&state, request.bucket_id, request.agreement_id).await?;

    let (bucket_id, new_start_seq) = (request.bucket_id, request.new_start_seq);
    let commitment = state
        .blocking_storage(move |storage| storage.delete_before(bucket_id, new_start_seq))
        .await??;
    let Commitment {
        mmr_root,
        start_seq,
        leaf_count,
    } = commitment;

    let provider_signatures =
        state.sign_commitment(request.bucket_id, agreement.agreement_id, commitment)?;

    Ok(Json(DeleteResponse {
        mmr_root,
        start_seq,
        leaf_count,
        provider_signatures,
    }))
}

// ─────────────────────────────────────────────────────────────────────────────
// Replica Sync
// ─────────────────────────────────────────────────────────────────────────────

async fn get_mmr_peaks(
    State(state): State<Arc<ProviderState>>,
    headers: axum::http::HeaderMap,
    Query(query): Query<MmrPeaksQuery>,
) -> Result<Json<MmrPeaksResponse>, Error> {
    require_role(&state, &headers, "GET", query.bucket_id, Role::Reader).await?;
    require_agreement(&state, query.bucket_id, Role::Reader).await?;

    let commitment = match (query.mmr_root, query.start_seq, query.leaf_count) {
        (Some(mmr_root), Some(start_seq), Some(leaf_count)) => Some(Commitment {
            mmr_root,
            start_seq,
            leaf_count,
        }),
        (None, None, None) => None,
        _ => {
            return Err(Error::Decode {
                what: "GET /mmr_peaks query",
                reason: "mmr_root, start_seq and leaf_count must be given together".to_string(),
            })
        }
    };
    let bucket_id = query.bucket_id;
    let (mmr_root, peaks) = state
        .blocking_storage(move |storage| storage.get_mmr_peaks(bucket_id, commitment.as_ref()))
        .await??;

    Ok(Json(MmrPeaksResponse {
        bucket_id: query.bucket_id,
        mmr_root,
        peaks,
    }))
}

async fn fetch_nodes(
    State(state): State<Arc<ProviderState>>,
    Json(request): Json<FetchNodesRequest>,
) -> Result<Json<FetchNodesResponse>, Error> {
    require_bucket(&state, request.bucket_id, Role::Reader).await?;
    let hashes = request
        .hashes
        .iter()
        .map(|hash_str| decode_hash(hash_str))
        .collect::<Result<Vec<_>, Error>>()?;

    let nodes = state
        .blocking_storage(move |storage| {
            // A bulk fetch reports the nodes it has; a node that is absent or
            // unreadable is left out of the response.
            hashes
                .into_iter()
                .filter_map(|hash| {
                    let node = storage.get_node(&hash).ok().flatten()?;
                    Some(DownloadNodeResponse::new(hash, &node))
                })
                .collect::<Vec<_>>()
        })
        .await?;

    Ok(Json(FetchNodesResponse { nodes }))
}

// ─────────────────────────────────────────────────────────────────────────────
// Replica Sync Endpoints
// ─────────────────────────────────────────────────────────────────────────────

/// Get historical roots for a bucket.
///
/// Returns the current root (position 0) and historical roots (positions 1-6).
/// Note: Provider nodes don't track historical roots; only the chain does.
async fn get_historical_roots(
    State(state): State<Arc<ProviderState>>,
    headers: axum::http::HeaderMap,
    Query(query): Query<HistoricalRootsQuery>,
) -> Result<Json<HistoricalRootsResponse>, Error> {
    require_role(&state, &headers, "GET", query.bucket_id, Role::Reader).await?;

    let bucket = require_bucket(&state, query.bucket_id, Role::Reader).await?;

    Ok(Json(HistoricalRootsResponse {
        bucket_id: query.bucket_id,
        current_root: bucket.mmr_root,
        // Provider node doesn't track historical roots - chain does
        historical_roots: [
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        ],
        snapshot_block: 0, // Would need chain query for actual block
    }))
}

/// Sign [`AgreementTerms`] for a bucket owner, echoing the request but pinning
/// `price_per_byte` to the provider's own listed price (the client may have
/// proposed more).
///
/// TODO: requests are accepted automatically; let providers vet them later.
///
/// Returns one of several `503`s when a prerequisite is missing:
/// - `signing_unavailable` — no `--keyfile`.
/// - `chain_state_not_ready` — `current_anchor_block` and `request_timeout` are
///   not both known from the chain yet.
/// - `provider_info_unavailable` — provider not registered on chain yet; the
///   chain-state coordinator clears this automatically once registration lands, no
///   restart needed.
/// - `provider_key_mismatch` — the local signing key differs from the registered
///   on-chain `public_key`; signed terms would never verify. Clears on the next
///   provider-info refresh once the keys agree. Not specific to this endpoint:
///   the guard is in [`provider_types::ProviderSigner::sign`], so `/commit`, `/commitment`,
///   `/checkpoint-signature` and deletion proofs return it too.
async fn negotiate_terms(
    State(state): State<Arc<ProviderState>>,
    Json(req): Json<NegotiateRequest>,
) -> Result<Json<SignedTerms>, Error> {
    let signer = state.signer.as_ref().ok_or(SigningRefused::NoKey)?;

    // Both the anchor block and RequestTimeout must be known before we can sign
    // — otherwise we'd emit unbounded or already-expired terms.
    let anchor_block = state
        .chain_state
        .current_anchor_block
        .load(std::sync::atomic::Ordering::Relaxed);
    let request_timeout = state
        .chain_state
        .constants
        .read()
        .as_ref()
        .map(|c| c.request_timeout)
        .unwrap_or(0);
    if anchor_block == 0 || request_timeout == 0 {
        return Err(Error::ChainStateNotReady);
    }

    // Validate against the provider's on-chain settings. `None` means not
    // registered yet; the coordinator populates it once registration lands.
    let info = state
        .chain_state
        .provider_info
        .read()
        .clone()
        .ok_or(SigningRefused::Unregistered)?;

    // Signing with a key the chain doesn't know about produces terms that can
    // never be redeemed — fail fast instead. Checked against the snapshot this
    // request is already using, so a re-registration heals it on the next
    // refresh without a restart.
    signer.ensure_key_matches(&info)?;

    negotiate::validate_request(&req, &info)?;

    let terms: AgreementTermsOf = AgreementTerms {
        owner: req.owner,
        max_bytes: req.max_bytes,
        duration: req.duration,
        price_per_byte: info.settings.price_per_byte,
        valid_until: anchor_block.saturating_add(request_timeout),
        nonce: req.nonce,
        bucket: req.bucket.into(),
        replica_params: req.replica_params,
    };
    Ok(Json(signer.sign_terms(&info, terms)?))
}

/// Get replica sync status for a bucket.
///
/// Returns the local MMR state and sync status.
async fn get_replica_sync_status(
    State(state): State<Arc<ProviderState>>,
    headers: axum::http::HeaderMap,
    Query(query): Query<BucketSyncStatusQuery>,
) -> Result<Json<BucketSyncStatusResponse>, Error> {
    require_role(&state, &headers, "GET", query.bucket_id, Role::Reader).await?;

    let bucket = require_bucket(&state, query.bucket_id, Role::Reader).await?;

    Ok(Json(BucketSyncStatusResponse {
        bucket_id: query.bucket_id,
        local_mmr_root: bucket.mmr_root,
        local_leaf_count: bucket.leaf_count,
        last_sync_block: None, // Would be tracked by coordinator
        syncing: false,        // Would check coordinator state
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower::ServiceExt;

    /// Status of a `POST` with `body` through [`read_body`].
    async fn read_body_status(body: Body) -> StatusCode {
        let app = Router::new()
            .route("/", post(|| async { "handled" }))
            .layer(from_fn(read_body));
        let request = Request::post("/").body(body).unwrap();
        app.oneshot(request).await.unwrap().status()
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_not_sent_in_time_gets_408() {
        let stalled = futures::stream::pending::<Result<axum::body::Bytes, std::io::Error>>();
        assert_eq!(
            read_body_status(Body::from_stream(stalled)).await,
            StatusCode::REQUEST_TIMEOUT
        );
    }

    #[tokio::test]
    async fn read_body_maps_body_errors_to_status() {
        assert_eq!(
            read_body_status(Body::from(vec![0u8; MAX_REQUEST_BODY + 1])).await,
            StatusCode::PAYLOAD_TOO_LARGE
        );
        let failing = futures::stream::once(async {
            Err::<axum::body::Bytes, _>(std::io::Error::other("connection reset"))
        });
        assert_eq!(
            read_body_status(Body::from_stream(failing)).await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(read_body_status(Body::from("{}")).await, StatusCode::OK);
    }

    #[test]
    fn client_ip_trusts_forwarded_for_only_from_trusted_proxies() {
        let proxy: IpAddr = "10.0.0.1".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "1.1.1.1, 2.2.2.2".parse().unwrap());

        // The proxy appends the address it saw; earlier entries are the client's.
        assert_eq!(
            client_ip(proxy, &headers, &TrustedProxies::new(&[proxy])),
            "2.2.2.2".parse::<IpAddr>().unwrap()
        );
        assert_eq!(client_ip(proxy, &headers, &TrustedProxies::new(&[])), proxy);
        assert_eq!(
            client_ip(proxy, &HeaderMap::new(), &TrustedProxies::new(&[proxy])),
            proxy
        );
    }

    #[test]
    fn client_ip_skips_trusted_proxies_in_a_chain() {
        let cdn: IpAddr = "10.0.0.2".parse().unwrap();
        let nginx: IpAddr = "10.0.0.1".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            "9.9.9.9, 1.1.1.1, 10.0.0.2".parse().unwrap(),
        );

        assert_eq!(
            client_ip(nginx, &headers, &TrustedProxies::new(&[cdn, nginx])),
            "1.1.1.1".parse::<IpAddr>().unwrap()
        );
        // An IPv4-mapped peer matches the IPv4 entry.
        let mapped: IpAddr = "::ffff:10.0.0.1".parse().unwrap();
        assert_eq!(
            client_ip(mapped, &headers, &TrustedProxies::new(&[cdn, nginx])),
            "1.1.1.1".parse::<IpAddr>().unwrap()
        );
    }

    /// Some proxies write the client's port into the entry. Such a client
    /// must still get its own rate-limit bucket, not the proxy's.
    #[test]
    fn client_ip_reads_an_entry_with_a_port() {
        let proxy: IpAddr = "10.0.0.1".parse().unwrap();
        let trusted_proxies = TrustedProxies::new(&[proxy]);
        let forwarded = |entry: &str| {
            let mut headers = HeaderMap::new();
            headers.insert("x-forwarded-for", entry.parse().unwrap());
            client_ip(proxy, &headers, &trusted_proxies)
        };

        assert_eq!(
            forwarded("1.1.1.1:80"),
            "1.1.1.1".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            forwarded("[2001:db8::1]:443"),
            "2001:db8::1".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            forwarded("[2001:db8::1]"),
            "2001:db8::1".parse::<IpAddr>().unwrap()
        );
        assert_eq!(forwarded("unknown"), proxy);
        assert_eq!(forwarded("[2001:db8::1"), proxy);
        assert_eq!(forwarded("[]"), proxy);
    }

    /// A client writes bytes that are not UTF-8 into `X-Forwarded-For` and
    /// the proxy appends the client's address. The client must not get the
    /// proxy's rate-limit bucket.
    #[test]
    fn client_ip_reads_the_proxy_entry_after_non_utf8_bytes() {
        let proxy: IpAddr = "10.0.0.1".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            axum::http::HeaderValue::from_bytes(b"\xff, 1.1.1.1").unwrap(),
        );
        assert_eq!(
            client_ip(proxy, &headers, &TrustedProxies::new(&[proxy])),
            "1.1.1.1".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn rate_limit_key_groups_ipv6_by_slash_64() {
        let key = |ip: &str| rate_limit_key(ip.parse().unwrap());
        assert_eq!(key("1.2.3.4"), "1.2.3.4");
        assert_eq!(key("2001:db8:1:2::1"), key("2001:db8:1:2:ffff::9"));
        assert_ne!(key("2001:db8:1:2::1"), key("2001:db8:1:3::1"));
    }
}
