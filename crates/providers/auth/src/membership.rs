// SPDX-License-Identifier: Apache-2.0

//! Bucket membership and the role ladder. Resolution is left to
//! [`MembershipResolver`] and change notification to [`MembershipInvalidations`],
//! so this crate needs no chain dependency.

use crate::error::MembershipError;
use moka::future::{Cache, CacheBuilder};
use moka::Expiry;
use sp_core::crypto::AccountId32;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use storage_primitives::{AgreementId, BucketId, Commitment, Role, Visibility};

/// A bucket member and the role they hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// The member's on-chain account.
    pub account: AccountId32,
    /// What that account may do in the bucket.
    pub role: Role,
}

impl From<(AccountId32, Role)> for Member {
    fn from((account, role): (AccountId32, Role)) -> Self {
        Self { account, role }
    }
}

/// The role of this node's agreement on a bucket. The on-chain role also
/// contains the replica sync terms; access control does not read them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgreementRole {
    /// The node receives writes for the bucket.
    Primary,
    /// The node syncs the bucket from other providers.
    Replica,
}

/// This node's own storage agreement on a bucket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalBucketAgreement {
    /// Whether this node is a primary or a replica for the bucket.
    pub role: AgreementRole,
    /// The agreement's id within the bucket. The node signs it into every
    /// commitment for the bucket.
    pub agreement_id: AgreementId,
    /// The agreement's quota, in bytes.
    pub max_bytes: u64,
    /// Anchor block where the agreement's paid term ends.
    pub expires_at: u32,
}

impl LocalBucketAgreement {
    /// Whether this node's agreement on the bucket is a replica agreement.
    pub fn is_replica_agreement(&self) -> bool {
        self.role == AgreementRole::Replica
    }

    /// Whether the node may still take writes for this agreement at `anchor_block`.
    pub fn is_writable_at(&self, anchor_block: u32) -> bool {
        anchor_block < self.expires_at
    }
}

/// Everything access control and bucket initialization need about one
/// bucket, resolved in one call at one block and cached as one entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BucketAccess {
    pub members: Vec<Member>,
    pub visibility: Visibility,
    /// `None`: this node has no agreement on the bucket.
    pub local_agreement: Option<LocalBucketAgreement>,
    /// Commitment of the bucket's on-chain snapshot. `None`: the bucket has
    /// no snapshot.
    pub snapshot: Option<Commitment>,
}

impl BucketAccess {
    /// A member-only bucket: the fail-safe shape for a bucket whose visibility
    /// is not known (missing on chain, or a fixed test member set).
    pub fn private(members: Vec<Member>) -> Self {
        Self {
            members,
            visibility: Visibility::Private,
            local_agreement: None,
            snapshot: None,
        }
    }

    /// The role `account` holds as a bucket member.
    pub fn role_of(&self, account: &AccountId32) -> Option<Role> {
        self.members
            .iter()
            .find(|m| &m.account == account)
            .map(|m| m.role)
    }

    /// This node holds a replica agreement on the bucket.
    pub fn serves_as_replica(&self) -> bool {
        self.local_agreement
            .as_ref()
            .is_some_and(|agreement| agreement.is_replica_agreement())
    }
}

/// Whether `granted` meets `required`: `Admin` > `Writer` > `Reader`.
/// Matched over the pair so a new [`Role`] fails to compile here.
pub fn role_satisfies(required: Role, granted: Role) -> bool {
    match (required, granted) {
        // Any member of the bucket can read.
        (Role::Reader, Role::Reader | Role::Writer | Role::Admin) => true,
        (Role::Writer, Role::Writer | Role::Admin) => true,
        (Role::Writer, Role::Reader) => false,
        (Role::Admin, Role::Admin) => true,
        (Role::Admin, Role::Reader | Role::Writer) => false,
    }
}

/// Cached access entry for a bucket: the bucket's own state plus this node's
/// agreement on it, resolved in one chain read, so they expire and invalidate
/// together. `access.visibility` always equals the chain's, so `Private`
/// together with a replica agreement is a valid entry: the replica of a
/// private bucket, which the design has serve everyone.
#[derive(Debug, Clone)]
pub(crate) struct CachedMembership {
    pub(crate) access: BucketAccess,
    fetched_at: Instant,
}

impl CachedMembership {
    fn new(access: BucketAccess) -> Self {
        Self {
            access,
            fetched_at: Instant::now(),
        }
    }

    /// How long ago this entry was fetched.
    fn age(&self) -> Duration {
        self.fetched_at.elapsed()
    }

    fn is_fresh(&self, ttl: Duration) -> bool {
        self.age() < ttl
    }

    pub(crate) fn role_of(&self, account: &AccountId32) -> Option<Role> {
        self.access.role_of(account)
    }
}

/// Trait for resolving bucket membership and visibility (enables mocking in
/// tests).
#[async_trait::async_trait]
pub trait MembershipResolver: Send + Sync {
    /// The members of `bucket_id`, whether its reads are member-only, and this
    /// node's agreement on it. An empty member set means nobody is a member — either the bucket does not
    /// exist, or it holds no members.
    async fn fetch_access(&self, bucket_id: BucketId) -> Result<BucketAccess, MembershipError>;
}

/// So a boxed resolver still satisfies the `impl MembershipResolver` bound.
#[async_trait::async_trait]
impl<T: MembershipResolver + ?Sized> MembershipResolver for Box<T> {
    async fn fetch_access(&self, bucket_id: BucketId) -> Result<BucketAccess, MembershipError> {
        (**self).fetch_access(bucket_id).await
    }
}

/// A [`MembershipResolver`] that returns the same fixed answers for every
/// bucket. Used by tests across crates; [`Self::private`] is the fail-safe
/// member-only shape.
#[cfg(any(test, feature = "test-helpers"))]
pub struct StaticMembershipResolver {
    /// Returned by `fetch_access` for every bucket.
    pub access: BucketAccess,
}

#[cfg(any(test, feature = "test-helpers"))]
impl StaticMembershipResolver {
    /// Returns `access` for every bucket.
    pub fn new(access: BucketAccess) -> Self {
        Self { access }
    }

    /// Member-only buckets (auth always required) with the given members and
    /// an unlimited primary agreement.
    pub fn private(members: Vec<Member>) -> Self {
        Self::new(BucketAccess {
            local_agreement: Some(LocalBucketAgreement {
                role: AgreementRole::Primary,
                agreement_id: Default::default(),
                max_bytes: u64::MAX,
                expires_at: u32::MAX,
            }),
            ..BucketAccess::private(members)
        })
    }

    /// Resolve every bucket as replica-held by this node.
    pub fn with_serves_as_replica(mut self) -> Self {
        self.access.local_agreement = Some(LocalBucketAgreement {
            role: AgreementRole::Replica,
            agreement_id: Default::default(),
            max_bytes: u64::MAX,
            expires_at: u32::MAX,
        });
        self
    }

    /// Resolve every bucket as a primary agreement with this quota.
    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.access.local_agreement = Some(LocalBucketAgreement {
            role: AgreementRole::Primary,
            agreement_id: Default::default(),
            max_bytes,
            expires_at: u32::MAX,
        });
        self
    }

    /// Give the resolved agreement this expiry block.
    pub fn with_expires_at(mut self, expires_at: u32) -> Self {
        if let Some(agreement) = self.access.local_agreement.as_mut() {
            agreement.expires_at = expires_at;
        }
        self
    }

    /// Resolve every bucket as one this node has no agreement on.
    pub fn without_agreement(mut self) -> Self {
        self.access.local_agreement = None;
        self
    }
}

#[cfg(any(test, feature = "test-helpers"))]
#[async_trait::async_trait]
impl MembershipResolver for StaticMembershipResolver {
    async fn fetch_access(&self, _bucket_id: BucketId) -> Result<BucketAccess, MembershipError> {
        Ok(self.access.clone())
    }
}

/// What a drain of a [`MembershipInvalidations`] feed found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invalidation {
    /// Nothing changed since the last drain — the common case, allocation-free.
    None,
    /// Exactly these buckets changed.
    Buckets(Vec<BucketId>),
    /// *Which* buckets changed is unknown: the feed lagged or restarted, so
    /// every cached member set must be dropped.
    All,
}

/// Feed telling the cache that bucket membership changed, drained before every
/// lookup.
///
/// Abstracted exactly like [`MembershipResolver`] and for the same reason: the
/// cache needs to know *that* a member set changed, not how that news travels,
/// so this crate needs no chain dependency. Draining is synchronous — it runs
/// on the authorization path, before any `.await`.
pub trait MembershipInvalidations: Send + Sync {
    /// Every invalidation observed since the last call. Must not block.
    fn drain(&self) -> Invalidation;
}

/// A feed that never invalidates anything, leaving the TTL as the only bound.
/// The default a cache is built with until [`MembershipCache::with_invalidations`]
/// supplies a real one.
struct NoInvalidations;

impl MembershipInvalidations for NoInvalidations {
    fn drain(&self) -> Invalidation {
        Invalidation::None
    }
}

/// How long a resident entry survives, measured from its most recent fetch —
/// so a bucket refreshed on every lookup keeps its full residency instead of
/// counting down from whenever it first entered the cache.
///
/// An entry is dropped once nothing can read it again: a non-empty set at
/// `max_stale`, past which it is too old to be fresh and too old to serve on
/// error; an empty one at `ttl`, since a refetch is due then anyway and an
/// empty set only ever denies, so it needs no stale-if-error grace.
struct MembershipExpiry {
    ttl: Duration,
    max_stale: Duration,
}

impl MembershipExpiry {
    fn residency(&self, value: &Arc<CachedMembership>) -> Duration {
        if value.access.members.is_empty() {
            self.ttl
        } else {
            self.max_stale
        }
    }
}

impl Expiry<BucketId, Arc<CachedMembership>> for MembershipExpiry {
    fn expire_after_create(
        &self,
        _key: &BucketId,
        value: &Arc<CachedMembership>,
        _created_at: Instant,
    ) -> Option<Duration> {
        Some(self.residency(value))
    }

    // Without this, moka's default keeps a refreshed entry's *original*
    // expiration instant (see `Expiry::expire_after_update`'s default:
    // `duration_until_expiry`, unchanged) - so a bucket looked up more than
    // once would count residency down from its first insert while
    // `CachedMembership::fetched_at` resets on every insert, and the two
    // clocks would silently diverge.
    fn expire_after_update(
        &self,
        _key: &BucketId,
        value: &Arc<CachedMembership>,
        _updated_at: Instant,
        _duration_until_expiry: Option<Duration>,
    ) -> Option<Duration> {
        Some(self.residency(value))
    }
}

/// TTL cache in front of a [`MembershipResolver`].
pub(crate) struct MembershipCache {
    /// Bounded by `max_entries`, with per-entry expiry from
    /// [`MembershipExpiry`]. Values are `Arc`-wrapped because moka clones the
    /// value on every `get` - without it, a cache hit would clone the whole
    /// member list on the auth hot path.
    cache: Cache<BucketId, Arc<CachedMembership>>,
    /// Invalidations processed so far. A lookup samples it before resolving and
    /// re-checks it after persisting: if it moved, the fetch raced an
    /// invalidation and the insert is undone rather than resurrecting revoked
    /// access for a full TTL.
    ///
    /// It is cache-wide, so invalidating one bucket also discards in-flight
    /// fetches for others - an extra re-resolve, never a wrong answer.
    epoch: AtomicU64,
    /// A lookup that misses fetches under its bucket's lock, so concurrent
    /// misses on one bucket make one chain read and other buckets do not wait.
    /// The lock contains the time of the bucket's last failed fetch, so a lookup
    /// that waited during that fetch reuses the failure. An entry exists only
    /// while a lookup holds or waits for it.
    fetch_locks: Mutex<HashMap<BucketId, FetchEntry>>,
    /// How long an entry is served before the chain is rechecked. Also bounds
    /// an empty entry's residency - see [`MembershipExpiry`].
    ttl: Duration,
    /// Stale-if-error ceiling: how old a cached entry may be and still be
    /// served when a refetch fails. Also bounds a non-empty entry's
    /// residency - see [`MembershipExpiry`].
    max_stale: Duration,
    /// Upper bound on resident entries, so an attacker walking bucket ids
    /// cannot grow the cache without limit.
    max_entries: u64,
    resolver: Box<dyn MembershipResolver>,
    invalidations: Box<dyn MembershipInvalidations>,
}

/// The time of the bucket's last failed fetch, behind the bucket's fetch lock.
type FetchLock = tokio::sync::Mutex<Option<Instant>>;

/// One bucket's entry in [`MembershipCache::fetch_locks`].
#[derive(Default)]
struct FetchEntry {
    lock: Arc<FetchLock>,
    /// Lookups that hold or wait for `lock`. The entry is removed at zero.
    users: usize,
}

/// A lookup's reference to its bucket's [`FetchLock`]. Dropping the last one
/// removes the bucket's entry from the map.
struct FetchSlot<'a> {
    locks: &'a Mutex<HashMap<BucketId, FetchEntry>>,
    bucket_id: BucketId,
    lock: Arc<FetchLock>,
}

impl<'a> FetchSlot<'a> {
    fn new(locks: &'a Mutex<HashMap<BucketId, FetchEntry>>, bucket_id: BucketId) -> Self {
        let mut map = locks.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = map.entry(bucket_id).or_default();
        entry.users += 1;
        Self {
            locks,
            bucket_id,
            lock: entry.lock.clone(),
        }
    }
}

impl Drop for FetchSlot<'_> {
    fn drop(&mut self) {
        let mut map = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = map.get_mut(&self.bucket_id) {
            entry.users -= 1;
            if entry.users == 0 {
                map.remove(&self.bucket_id);
            }
        }
    }
}

/// Time one resolver call may take. It runs under the bucket's fetch lock.
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// TTL for callers that don't set one. Matches `--auth-cache-ttl`'s default.
const DEFAULT_TTL: Duration = Duration::from_secs(30);

/// Stale-if-error ceiling for callers that don't set one. Matches
/// `--auth-max-stale`'s default.
const DEFAULT_MAX_STALE: Duration = Duration::from_secs(300);

/// Entry-count ceiling for callers that don't set one. Matches
/// `--auth-cache-max-entries`'s default.
const DEFAULT_MAX_ENTRIES: u64 = 10_000;

/// Rebuilt by `new()` and by every `with_*` that affects residency, since all
/// three are baked into the `Cache` at construction. Callers chain the
/// builders before the first lookup, so rebuilding an empty cache is free.
fn build_cache(
    max_entries: u64,
    ttl: Duration,
    max_stale: Duration,
) -> Cache<BucketId, Arc<CachedMembership>> {
    CacheBuilder::new(max_entries)
        .expire_after(MembershipExpiry { ttl, max_stale })
        .build()
}

impl MembershipCache {
    pub(crate) fn new(resolver: impl MembershipResolver + 'static) -> Self {
        Self {
            cache: build_cache(DEFAULT_MAX_ENTRIES, DEFAULT_TTL, DEFAULT_MAX_STALE),
            epoch: AtomicU64::new(0),
            fetch_locks: Mutex::default(),
            ttl: DEFAULT_TTL,
            max_stale: DEFAULT_MAX_STALE,
            max_entries: DEFAULT_MAX_ENTRIES,
            resolver: Box::new(resolver),
            invalidations: Box::new(NoInvalidations),
        }
    }

    /// Replace the invalidation feed. Without one, the TTL is the only bound.
    pub(crate) fn with_invalidations(
        mut self,
        feed: impl MembershipInvalidations + 'static,
    ) -> Self {
        self.invalidations = Box::new(feed);
        self
    }

    /// How long a resolved member set is served before the chain is rechecked.
    /// Defaults to 30 seconds.
    pub(crate) fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self.cache = build_cache(self.max_entries, self.ttl, self.max_stale);
        self
    }

    /// Override the default stale-if-error ceiling. Defaults to 5 minutes.
    pub(crate) fn with_max_stale(mut self, max_stale: Duration) -> Self {
        self.max_stale = max_stale;
        self.cache = build_cache(self.max_entries, self.ttl, self.max_stale);
        self
    }

    /// Override the default entry-count ceiling. Defaults to 10,000.
    pub(crate) fn with_max_entries(mut self, max_entries: u64) -> Self {
        self.max_entries = max_entries;
        self.cache = build_cache(self.max_entries, self.ttl, self.max_stale);
        self
    }

    /// Apply everything the feed has seen since the last lookup. Runs before
    /// the cache is consulted, so a change broadcast before this request
    /// arrived is honoured by *this* request rather than the next one.
    async fn drain_invalidations(&self) {
        match self.invalidations.drain() {
            Invalidation::None => {}
            Invalidation::Buckets(ids) => {
                for id in ids {
                    self.invalidate(id).await;
                }
            }
            Invalidation::All => self.invalidate_all(),
        }
    }

    /// Look up a caller's role in a bucket.
    /// Returns None if the caller is not a member.
    #[cfg(test)]
    pub(crate) async fn get_role(
        &self,
        bucket_id: BucketId,
        account: &AccountId32,
    ) -> Result<Option<Role>, MembershipError> {
        Ok(self.lookup(bucket_id).await?.role_of(account))
    }

    async fn fresh_entry(&self, bucket_id: BucketId) -> Option<Arc<CachedMembership>> {
        self.cache
            .get(&bucket_id)
            .await
            .filter(|entry| entry.is_fresh(self.ttl))
    }

    /// The bucket's cached access entry, resolved on a miss or once stale.
    pub(crate) async fn lookup(
        &self,
        bucket_id: BucketId,
    ) -> Result<Arc<CachedMembership>, MembershipError> {
        self.drain_invalidations().await;

        if let Some(entry) = self.fresh_entry(bucket_id).await {
            return Ok(entry);
        }
        let slot = FetchSlot::new(&self.fetch_locks, bucket_id);
        let waiting_since = Instant::now();
        let mut failed_at = slot.lock.lock().await;
        // A lookup that held the lock may have resolved the bucket. If any
        // invalidation landed during that fetch, the fetch did not cache its
        // result, so the next waiting lookup misses here and fetches again.
        self.drain_invalidations().await;
        if let Some(entry) = self.fresh_entry(bucket_id).await {
            return Ok(entry);
        }

        // Recorded before the await, so the persist below can tell whether an
        // invalidation landed while the resolver call was in flight.
        let epoch_before = self.epoch.load(Ordering::SeqCst);

        // Cache miss or stale — fetch from chain.
        let fetched = if failed_at.is_some_and(|failed_at| failed_at > waiting_since) {
            Err(MembershipError::Unavailable(
                "a concurrent fetch for this bucket failed".to_string(),
            ))
        } else {
            let fetched =
                tokio::time::timeout(FETCH_TIMEOUT, self.resolver.fetch_access(bucket_id))
                    .await
                    .unwrap_or_else(|_| {
                        Err(MembershipError::Unavailable(format!(
                            "no answer within {FETCH_TIMEOUT:?}"
                        )))
                    });
            if let Err(error) = &fetched {
                tracing::error!(bucket_id, "membership fetch failed: {error}");
            }
            *failed_at = fetched.is_err().then(Instant::now);
            fetched
        };
        match fetched {
            Ok(access) => {
                let entry = Arc::new(CachedMembership::new(access));
                // Cache it only if no invalidation landed during the fetch,
                // then check again: no lock spans the insert, so a bump can
                // still slip between the two lines. `invalidate` bumps
                // *before* removing and this reads *after* inserting, so of
                // the two, at least one always fires - either its removal
                // takes our entry, or we see its bump and undo ourselves.
                // Checking only once, either side, leaves the other ordering
                // free to resurrect the revoked member set for a full
                // `max_stale`.
                if self.epoch.load(Ordering::SeqCst) == epoch_before {
                    self.cache.insert(bucket_id, entry.clone()).await;
                    if self.epoch.load(Ordering::SeqCst) != epoch_before {
                        self.cache.invalidate(&bucket_id).await;
                        tracing::debug!(
                            bucket_id,
                            "membership cache: dropped a fetch that raced an invalidation"
                        );
                    }
                }
                tracing::debug!(
                    bucket_id,
                    members = entry.access.members.len(),
                    local_agreement = entry.access.local_agreement.is_some(),
                    replica = entry.access.serves_as_replica(),
                    "membership cache: resolved bucket access"
                );
                Ok(entry)
            }
            Err(e) => {
                // Drain again: a change for this bucket may have arrived during
                // the refetch, and a member set already known to be outdated
                // must not be served. Draining rather than comparing the epoch,
                // because the epoch is cache-wide - an unrelated bucket's change
                // keeps this one's stale-if-error grace.
                self.drain_invalidations().await;

                // stale-if-error, not stale-while-revalidate: stale data is
                // served only because a refetch failed, never merely because
                // the TTL lapsed. `max_stale` itself has exactly one owner,
                // `MembershipExpiry`: a resident entry is by construction no
                // older than `max_stale` (non-empty) or `ttl` (empty), so
                // reaching this point with an entry still in the cache and
                // refusing once it is gone are the same event, not two
                // separately-judged outcomes.
                if let Some(entry) = self.cache.get(&bucket_id).await {
                    tracing::warn!(
                        "Chain unreachable for bucket {} membership (age {:?}), serving stale data: {}",
                        bucket_id,
                        entry.age(),
                        e
                    );
                    return Ok(entry);
                }
                Err(e)
            }
        }
    }

    /// Drop the cached membership for `bucket_id`, if any, so the next lookup
    /// re-resolves it.
    ///
    /// The epoch is bumped *before* the removal, not after: `get_role`
    /// re-reads it *after* its own insert, so bumping first leaves only two
    /// safe orderings — either that insert lands first and this removal then
    /// deletes what it just wrote, or this removal runs first and that
    /// lookup's own re-read sees the new epoch and undoes its insert. Bumping
    /// afterwards would open a window where a lookup reads the old epoch,
    /// inserts, and re-reads before this removal has run, resurrecting the
    /// invalidated membership.
    async fn invalidate(&self, bucket_id: BucketId) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.cache.invalidate(&bucket_id).await;
        tracing::debug!(bucket_id, "membership cache: invalidated bucket");
    }

    /// Drop every cached membership. `moka`'s `invalidate_all` is O(1) - it
    /// bumps an internal cutoff rather than walking every entry - so unlike
    /// the old `DashMap::clear()` this is cheap on the request path
    /// regardless of how many buckets are resident.
    fn invalidate_all(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.cache.invalidate_all();
        tracing::info!("membership cache: invalidated every bucket");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{
        AgreementResolver, CountingResolver, FlakyResolver, Gated, QueuedInvalidations,
    };

    #[test]
    fn privilege_ladder_is_exhaustive() {
        // Every (required, granted) pair, so the ladder cannot be widened
        // without a test failing.
        for (required, granted, expected) in [
            (Role::Reader, Role::Reader, true),
            (Role::Reader, Role::Writer, true),
            (Role::Reader, Role::Admin, true),
            (Role::Writer, Role::Reader, false),
            (Role::Writer, Role::Writer, true),
            (Role::Writer, Role::Admin, true),
            (Role::Admin, Role::Reader, false),
            (Role::Admin, Role::Writer, false),
            (Role::Admin, Role::Admin, true),
        ] {
            assert_eq!(
                role_satisfies(required, granted),
                expected,
                "{granted:?} vs required {required:?}"
            );
        }
    }

    #[tokio::test]
    async fn serves_as_replica_is_true_only_for_a_replica_agreement() {
        let base = || StaticMembershipResolver::private(vec![]);
        for (resolver, expected) in [
            (base().with_serves_as_replica(), true),
            (base().with_max_bytes(10), false),
            (base().without_agreement(), false),
        ] {
            let entry = MembershipCache::new(resolver).lookup(1).await.unwrap();
            assert_eq!(entry.access.serves_as_replica(), expected);
        }
    }

    #[tokio::test]
    async fn one_miss_makes_one_resolver_call_and_keeps_the_agreement() {
        let calls = Arc::new(AtomicUsize::new(0));
        let cache = MembershipCache::new(AgreementResolver {
            max_bytes: 7,
            calls: calls.clone(),
        });

        let entry = cache.lookup(1).await.unwrap();
        cache.lookup(1).await.unwrap();

        assert_eq!(
            entry.access.local_agreement.as_ref().map(|a| a.max_bytes),
            Some(7)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// Two concurrent lookups of bucket 1, with the resolver held until both
    /// have started.
    async fn two_gated_lookups(
        cache: &MembershipCache,
        proceed: &AtomicBool,
    ) -> (
        Result<Arc<CachedMembership>, MembershipError>,
        Result<Arc<CachedMembership>, MembershipError>,
    ) {
        let (first, second, ()) = tokio::join!(cache.lookup(1), cache.lookup(1), async {
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            proceed.store(true, Ordering::SeqCst);
        });
        (first, second)
    }

    #[tokio::test]
    async fn concurrent_misses_on_one_bucket_make_one_resolver_call() {
        let calls = Arc::new(AtomicUsize::new(0));
        let proceed = Arc::new(AtomicBool::new(false));
        let cache = MembershipCache::new(Gated {
            inner: AgreementResolver {
                max_bytes: 7,
                calls: calls.clone(),
            },
            proceed: proceed.clone(),
        });

        let (first, second) = two_gated_lookups(&cache, &proceed).await;

        first.unwrap();
        second.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // The bucket's fetch lock is gone once no lookup uses it.
        assert!(cache.fetch_locks.lock().unwrap().is_empty());
    }

    /// Fails its first `failures` calls with `Unavailable`, then resolves an
    /// empty private bucket.
    struct FailsFirst {
        calls: Arc<AtomicUsize>,
        failures: usize,
    }

    #[async_trait::async_trait]
    impl MembershipResolver for FailsFirst {
        async fn fetch_access(&self, _: BucketId) -> Result<BucketAccess, MembershipError> {
            if self.calls.fetch_add(1, Ordering::SeqCst) < self.failures {
                Err(MembershipError::Unavailable("chain down".to_string()))
            } else {
                Ok(BucketAccess::private(vec![]))
            }
        }
    }

    #[tokio::test]
    async fn concurrent_misses_on_one_bucket_share_a_failed_fetch() {
        let calls = Arc::new(AtomicUsize::new(0));
        let proceed = Arc::new(AtomicBool::new(false));
        let cache = MembershipCache::new(Gated {
            inner: FailsFirst {
                calls: calls.clone(),
                failures: usize::MAX,
            },
            proceed: proceed.clone(),
        });

        let (first, second) = two_gated_lookups(&cache, &proceed).await;

        assert!(first.is_err() && second.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // A later lookup, with no fetch in flight, tries the chain again.
        assert!(cache.lookup(1).await.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn lookup_that_starts_after_a_failed_fetch_queries_the_chain() {
        let calls = Arc::new(AtomicUsize::new(0));
        let proceed = Arc::new(AtomicBool::new(false));
        let cache = MembershipCache::new(Gated {
            inner: FailsFirst {
                calls: calls.clone(),
                failures: 1,
            },
            proceed: proceed.clone(),
        });
        let first_done = AtomicBool::new(false);

        // `biased` polls the futures in the listed order, so the first lookup
        // takes the fetch lock before `waiting` queues on it. The tokio mutex
        // grants the lock in queue order, so `waiting` gets it before `late`,
        // which queues only after the first fetch failed.
        let (first, late, waiting, ()) = tokio::join!(
            biased;
            async {
                let result = cache.lookup(1).await;
                first_done.store(true, Ordering::SeqCst);
                result
            },
            async {
                while !first_done.load(Ordering::SeqCst) {
                    tokio::task::yield_now().await;
                }
                cache.lookup(1).await
            },
            cache.lookup(1),
            async {
                for _ in 0..10 {
                    tokio::task::yield_now().await;
                }
                proceed.store(true, Ordering::SeqCst);
            },
        );

        assert!(first.is_err());
        assert!(waiting.is_err());
        assert!(late.is_ok(), "late lookup returned {:?}", late.err());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn cancelled_fetch_lets_a_waiting_lookup_fetch() {
        let calls = Arc::new(AtomicUsize::new(0));
        let proceed = Arc::new(AtomicBool::new(false));
        let cache = MembershipCache::new(Gated {
            inner: AgreementResolver {
                max_bytes: 7,
                calls: calls.clone(),
            },
            proceed: proceed.clone(),
        });
        let mut first = Box::pin(cache.lookup(1));
        let mut second = Box::pin(cache.lookup(1));

        // The first lookup takes the fetch lock and stops inside the resolver.
        tokio::select! {
            biased;
            _ = &mut first => panic!("the resolver is gated"),
            () = async {
                while calls.load(Ordering::SeqCst) == 0 {
                    tokio::task::yield_now().await;
                }
            } => {}
        }
        // The second lookup queues on the lock: `lookup` has no await between
        // `FetchSlot::new` and `lock()`, so `users == 2` means it is queued.
        tokio::select! {
            biased;
            _ = &mut second => panic!("the first lookup holds the lock"),
            () = tokio::task::yield_now() => {}
        }
        assert_eq!(cache.fetch_locks.lock().unwrap()[&1].users, 2);

        drop(first);
        proceed.store(true, Ordering::SeqCst);

        second.await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(cache.fetch_locks.lock().unwrap().is_empty());
    }

    struct Hangs(Arc<AtomicUsize>);

    #[async_trait::async_trait]
    impl MembershipResolver for Hangs {
        async fn fetch_access(&self, _: BucketId) -> Result<BucketAccess, MembershipError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            std::future::pending().await
        }
    }

    #[tokio::test(start_paused = true)]
    async fn fetch_without_an_answer_fails_after_the_timeout() {
        let calls = Arc::new(AtomicUsize::new(0));
        let cache = MembershipCache::new(Hangs(calls.clone()));
        let started = tokio::time::Instant::now();

        // The outer timeout turns a missing fetch timeout into a failure, not a
        // hung test.
        let (first, second) = tokio::time::timeout(2 * FETCH_TIMEOUT, async {
            tokio::join!(cache.lookup(1), cache.lookup(1))
        })
        .await
        .expect("a lookup gives up after FETCH_TIMEOUT");

        assert!(started.elapsed() >= FETCH_TIMEOUT);
        assert!(matches!(first, Err(MembershipError::Unavailable(_))));
        // The waiting lookup reuses the timed-out fetch.
        assert!(matches!(second, Err(MembershipError::Unavailable(_))));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(cache.fetch_locks.lock().unwrap().is_empty());
    }

    #[test]
    fn role_of_finds_each_member_and_rejects_strangers() {
        let alice = AccountId32::new([1u8; 32]);
        let bob = AccountId32::new([2u8; 32]);
        let charlie = AccountId32::new([3u8; 32]);

        let entry = CachedMembership::new(BucketAccess::private(vec![
            (alice.clone(), Role::Admin).into(),
            (bob.clone(), Role::Writer).into(),
            (charlie.clone(), Role::Reader).into(),
        ]));

        assert_eq!(entry.role_of(&alice), Some(Role::Admin));
        assert_eq!(entry.role_of(&bob), Some(Role::Writer));
        assert_eq!(entry.role_of(&charlie), Some(Role::Reader));

        let unknown = AccountId32::new([4u8; 32]);
        assert_eq!(entry.role_of(&unknown), None);
    }

    #[test]
    fn entries_go_stale_once_the_ttl_elapses() {
        let entry = CachedMembership::new(BucketAccess::private(vec![]));
        assert!(entry.is_fresh(Duration::from_secs(60)));
        assert!(!entry.is_fresh(Duration::ZERO));
    }

    // ── MembershipInvalidations ────────────────────────────────────────────

    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    #[tokio::test]
    async fn invalidating_a_never_cached_bucket_leaves_the_map_empty() {
        // The chain-wide membership feed carries every bucket's changes:
        // `BlockEvent::BucketMembershipChanged` is decoded by pallet and event
        // name only (provider-node/src/event_decoding.rs), with no
        // is-this-our-bucket predicate, so `invalidate` is routinely called
        // for buckets this cache has never seen. It must be a no-op on the
        // map, not a slot-creating write - otherwise every chain-wide
        // membership event permanently grows the map by one entry for a
        // bucket that will never be looked up.
        let cache = MembershipCache::new(StaticMembershipResolver::private(vec![]))
            .with_ttl(Duration::from_secs(300));

        cache.invalidate(42).await;

        // `entry_count()` is eventually consistent - settle it first so this
        // assertion reflects the invalidate above, not a stale count.
        cache.cache.run_pending_tasks().await;
        assert_eq!(
            cache.cache.entry_count(),
            0,
            "invalidating a bucket that was never cached must not create an entry for it"
        );
    }

    #[tokio::test]
    async fn invalidation_applies_to_the_request_that_drains_it() {
        let account = AccountId32::new([3u8; 32]);
        let calls = Arc::new(AtomicUsize::new(0));
        let feed = QueuedInvalidations::new();
        let cache = MembershipCache::new(CountingResolver {
            account: account.clone(),
            calls: calls.clone(),
        })
        .with_ttl(Duration::from_secs(300))
        .with_invalidations(feed.clone());

        // Populate a fresh cache entry.
        cache.get_role(1, &account).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // An event for this bucket arrives after the entry was cached, but
        // before the next lookup — nothing has drained it yet.
        feed.queue(Invalidation::Buckets(vec![1]));

        // The very next lookup must itself honour the event, not the one
        // after: the drain runs before the freshness check, so a change
        // broadcast before a request arrives is applied to that request.
        cache.get_role(1, &account).await.unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "the request that drains the event must itself re-resolve"
        );
    }

    #[tokio::test]
    async fn invalidate_all_discards_an_in_flight_refetch_of_a_cached_bucket() {
        // `invalidate_all`'s job is to stop an already-cached entry's in-flight
        // refetch from resurrecting pre-invalidation data — the same guarantee
        // `invalidate` gives a single bucket, applied to every cached bucket at
        // once.
        let account = AccountId32::new([9u8; 32]);
        let calls = Arc::new(AtomicUsize::new(0));
        let proceed = Arc::new(AtomicBool::new(true));
        // Zero TTL: every lookup treats the cached entry as stale and refetches,
        // so the second lookup below is a genuine in-flight race rather than a
        // cache hit that never touches the resolver.
        let cache = Arc::new(
            MembershipCache::new(Gated {
                inner: CountingResolver {
                    account: account.clone(),
                    calls: calls.clone(),
                },
                proceed: proceed.clone(),
            })
            .with_ttl(Duration::ZERO),
        );

        // Seed an existing, cached entry for bucket 1.
        cache.get_role(1, &account).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // The next lookup must refetch (TTL is zero) and this time blocks
        // inside `fetch_access` until `proceed` flips.
        proceed.store(false, Ordering::SeqCst);
        let in_flight = {
            let cache = cache.clone();
            let account = account.clone();
            tokio::spawn(async move { cache.get_role(1, &account).await })
        };

        // Wait until that refetch has actually started before invalidating,
        // so the race is real rather than accidental ordering.
        while calls.load(Ordering::SeqCst) == 1 {
            tokio::task::yield_now().await;
        }

        // An invalidation lands while that refetch is still in flight.
        cache.invalidate_all();

        // Let the refetch complete.
        proceed.store(true, Ordering::SeqCst);
        let role = in_flight.await.unwrap().unwrap();
        assert_eq!(role, Some(Role::Admin));

        // The in-flight refetch's result must not have been persisted: the
        // entry is gone entirely, not just blanked, so nothing is left to
        // resurrect the pre-invalidation membership it fetched.
        assert!(
            cache.cache.get(&1).await.is_none(),
            "invalidate_all landing mid-refetch must discard that refetch's result"
        );

        // Proof that goes beyond internals: with nothing cached, the next
        // lookup must hit the resolver again rather than reading a
        // resurrected membership back out.
        cache.get_role(1, &account).await.unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            3,
            "no entry should remain cached after the discarded refetch, so this lookup must re-resolve"
        );
    }

    #[tokio::test]
    async fn invalidate_discards_an_in_flight_refetch_of_a_cached_bucket() {
        // Same race as `invalidate_all`'s test above, but through the
        // per-bucket `invalidate` path: a targeted invalidation must guard an
        // in-flight refetch exactly as a wholesale one does.
        let account = AccountId32::new([10u8; 32]);
        let calls = Arc::new(AtomicUsize::new(0));
        let proceed = Arc::new(AtomicBool::new(true));
        let cache = Arc::new(
            MembershipCache::new(Gated {
                inner: CountingResolver {
                    account: account.clone(),
                    calls: calls.clone(),
                },
                proceed: proceed.clone(),
            })
            .with_ttl(Duration::ZERO),
        );

        cache.get_role(1, &account).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        proceed.store(false, Ordering::SeqCst);
        let in_flight = {
            let cache = cache.clone();
            let account = account.clone();
            tokio::spawn(async move { cache.get_role(1, &account).await })
        };

        while calls.load(Ordering::SeqCst) == 1 {
            tokio::task::yield_now().await;
        }

        // A targeted invalidation for the same bucket lands mid-refetch.
        cache.invalidate(1).await;

        proceed.store(true, Ordering::SeqCst);
        let role = in_flight.await.unwrap().unwrap();
        assert_eq!(role, Some(Role::Admin));

        assert!(
            cache.cache.get(&1).await.is_none(),
            "invalidate landing mid-refetch must discard that refetch's result"
        );

        cache.get_role(1, &account).await.unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            3,
            "no entry should remain cached after the discarded refetch, so this lookup must re-resolve"
        );
    }

    #[tokio::test]
    async fn invalidate_discards_an_in_flight_fetch_of_a_bucket_that_was_never_cached() {
        // The case a presence-only guard cannot cover: nothing was ever
        // cached for this bucket, so a vacant entry after the fetch cannot be
        // told apart from an ordinary first-time miss unless something else
        // records that an invalidation happened while the fetch was in
        // flight. A long TTL rules out the alternative explanation that the
        // entry simply went stale on its own.
        let account = AccountId32::new([11u8; 32]);
        let calls = Arc::new(AtomicUsize::new(0));
        let proceed = Arc::new(AtomicBool::new(false));
        let cache = Arc::new(
            MembershipCache::new(Gated {
                inner: CountingResolver {
                    account: account.clone(),
                    calls: calls.clone(),
                },
                proceed: proceed.clone(),
            })
            .with_ttl(Duration::from_secs(300)),
        );

        // No seed lookup: bucket 1 has never been cached.
        let in_flight = {
            let cache = cache.clone();
            let account = account.clone();
            tokio::spawn(async move { cache.get_role(1, &account).await })
        };

        // Wait until the first-ever fetch has actually started.
        while calls.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }

        // An invalidation for this bucket lands while its first-ever fetch is
        // still in flight.
        cache.invalidate(1).await;

        proceed.store(true, Ordering::SeqCst);
        let role = in_flight.await.unwrap().unwrap();
        assert_eq!(role, Some(Role::Admin));

        assert!(
            cache.cache.get(&1).await.is_none(),
            "an invalidation landing mid-fetch of a never-cached bucket must still discard that fetch's result"
        );

        cache.get_role(1, &account).await.unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "the discarded first-ever fetch must not have been cached, so this lookup must re-resolve"
        );
    }

    #[tokio::test]
    async fn an_unrelated_invalidation_still_allows_serving_stale() {
        // The other side of the bound: bucket 2's member set changing says
        // nothing about bucket 1, so it must not cost bucket 1 its
        // stale-if-error grace. Guards against reaching for the cache-wide
        // epoch here - that would refuse on exactly this case while still
        // missing the one above, since an undrained event bumps no epoch.
        let account = AccountId32::new([30u8; 32]);
        let calls = Arc::new(AtomicUsize::new(0));
        let proceed = Arc::new(AtomicBool::new(true));
        let cache = Arc::new(
            MembershipCache::new(Gated {
                inner: FlakyResolver {
                    account: account.clone(),
                    calls: calls.clone(),
                },
                proceed: proceed.clone(),
            })
            .with_ttl(Duration::ZERO)
            .with_max_stale(Duration::from_secs(300)),
        );

        // Seed bucket 1.
        cache.get_role(1, &account).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // The gate holds every call, including the seed above - close it now so
        // the refetch below blocks instead.
        proceed.store(false, Ordering::SeqCst);

        // Second lookup refetches (TTL zero) and blocks before failing.
        let in_flight = {
            let cache = cache.clone();
            let account = account.clone();
            tokio::spawn(async move { cache.get_role(1, &account).await })
        };

        while calls.load(Ordering::SeqCst) == 1 {
            tokio::task::yield_now().await;
        }

        // An unrelated bucket is invalidated while bucket 1's refetch is in
        // flight, bumping the cache-wide epoch without touching bucket 1's
        // entry at all.
        cache.invalidate(2).await;

        proceed.store(true, Ordering::SeqCst);
        let result = in_flight.await.unwrap();

        assert_eq!(
            result.expect("an unrelated bucket's change must not refuse this one"),
            Some(Role::Admin),
            "bucket 1's cached role is still within max_stale and nothing said it changed"
        );
    }

    #[tokio::test]
    async fn an_undrained_event_for_this_bucket_is_not_served_stale() {
        // The window: an event for *this* bucket arrives after this
        // request's own drain, and no concurrent request drains it either. The cached member set is known-outdated by the
        // time the error arm runs, so it must not be served.
        let account = AccountId32::new([31u8; 32]);
        let calls = Arc::new(AtomicUsize::new(0));
        let proceed = Arc::new(AtomicBool::new(true));
        let feed = QueuedInvalidations::new();
        let cache = Arc::new(
            MembershipCache::new(Gated {
                inner: FlakyResolver {
                    account: account.clone(),
                    calls: calls.clone(),
                },
                proceed: proceed.clone(),
            })
            .with_ttl(Duration::ZERO)
            .with_max_stale(Duration::from_secs(300))
            .with_invalidations(feed.clone()),
        );

        cache.get_role(1, &account).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // The gate holds every call, including the seed above - close it now so
        // the refetch below blocks instead.
        proceed.store(false, Ordering::SeqCst);

        let in_flight = {
            let cache = cache.clone();
            let account = account.clone();
            tokio::spawn(async move { cache.get_role(1, &account).await })
        };

        while calls.load(Ordering::SeqCst) == 1 {
            tokio::task::yield_now().await;
        }

        // Bucket 1's membership changed while its refetch was in flight.
        // Nothing drains this: the in-flight request already drained, and no
        // other request is running.
        feed.queue(Invalidation::Buckets(vec![1]));

        proceed.store(true, Ordering::SeqCst);
        let result = in_flight.await.unwrap();

        assert!(
            matches!(result, Err(MembershipError::Unavailable(_))),
            "a pending event for this very bucket must stop its cached member set \
             being served stale, got {result:?}"
        );
    }

    // ── max_stale (stale-if-error bound) ───────────────────────────────────

    #[tokio::test]
    async fn stale_membership_within_max_stale_is_still_served() {
        // When the chain fails, a cached entry is served stale as long as it
        // is still resident - and residency is exactly `max_stale` (see
        // `MembershipExpiry`), so this covers the "still there" side of that
        // one boundary.
        let account = AccountId32::new([20u8; 32]);
        let calls = Arc::new(AtomicUsize::new(0));
        let cache = MembershipCache::new(FlakyResolver {
            account: account.clone(),
            calls: calls.clone(),
        })
        .with_ttl(Duration::ZERO) // force every lookup to attempt a refetch
        .with_max_stale(Duration::from_secs(300)); // generously within bound

        // Seed a cached entry via the resolver's one successful call.
        let role = cache.get_role(1, &account).await.unwrap();
        assert_eq!(role, Some(Role::Admin));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Second lookup: TTL is zero, so this attempts a refetch, which
        // fails. The cached entry is a moment old - comfortably within
        // max_stale - so it must still be served.
        let role = cache.get_role(1, &account).await.unwrap();
        assert_eq!(
            role,
            Some(Role::Admin),
            "an entry within max_stale must still be served when the chain fails"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn stale_membership_past_max_stale_is_refused() {
        let account = AccountId32::new([21u8; 32]);
        let calls = Arc::new(AtomicUsize::new(0));
        let cache = MembershipCache::new(FlakyResolver {
            account: account.clone(),
            calls: calls.clone(),
        })
        .with_ttl(Duration::ZERO) // force every lookup to attempt a refetch
        .with_max_stale(Duration::from_millis(50));

        let role = cache.get_role(1, &account).await.unwrap();
        assert_eq!(role, Some(Role::Admin));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Age the entry genuinely past max_stale rather than leaning on a
        // zero bound, so this exercises real elapsed time.
        tokio::time::sleep(Duration::from_millis(100)).await;

        // The lookup refetches (TTL zero), the refetch fails, and
        // `MembershipExpiry` has already evicted the entry by this point -
        // there is no cached member set left to fall back on, so the
        // request is refused. Refusal is that eviction, not a separate age
        // check: an age gate separate from the cache's own expiry could
        // disagree with it, so the two are one and the same thing.
        let result = cache.get_role(1, &account).await;
        assert!(
            matches!(result, Err(MembershipError::Unavailable(_))),
            "an entry older than max_stale must not be served on chain failure, got {result:?}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Residency deliberately not asserted beyond the refusal above: a
        // later successful refetch is unaffected regardless, since `insert`
        // overwrites whatever was there.
    }

    // ── bounding the cache ─────────────────────────────────────────────────
    //
    // The three tests below pin what the bound has to do: cap the entry
    // count, and stop holding an entry once nothing can read it again.

    #[tokio::test]
    async fn cache_size_is_bounded_by_max_entries() {
        // Walking `bucket_id = 1..N` with a self-signed header grows the map
        // by one permanent entry per distinct id - any keypair verifies,
        // membership is what's checked. Once bounded, resident entries must
        // never exceed the configured ceiling.
        let account = AccountId32::new([50u8; 32]);
        let cache = MembershipCache::new(StaticMembershipResolver::private(vec![(
            account.clone(),
            Role::Reader,
        )
            .into()]))
        .with_ttl(Duration::from_secs(300))
        .with_max_entries(8);

        for bucket_id in 0..64 {
            cache.get_role(bucket_id, &account).await.unwrap();
        }

        // `entry_count()` is eventually consistent - settle it first so this
        // reflects the 64 inserts above, not a lagging count.
        cache.cache.run_pending_tasks().await;
        assert!(
            cache.cache.entry_count() <= 8,
            "resident entries ({}) must not exceed max_entries (8)",
            cache.cache.entry_count()
        );
    }

    #[tokio::test]
    async fn an_entry_past_max_stale_does_not_remain_resident_forever() {
        // Today `max_stale` only gates whether a *failed* refetch may still
        // serve a cached entry (`stale_membership_past_max_stale_is_refused`
        // above) - nothing removes the entry itself once it ages past that
        // bound, so a bucket the chain will never be asked about again stays
        // resident for the life of the process. Once bounded, an entry past
        // `max_stale` must be gone, not merely unserved.
        let account = AccountId32::new([51u8; 32]);
        let cache = MembershipCache::new(StaticMembershipResolver::private(vec![(
            account.clone(),
            Role::Reader,
        )
            .into()]))
        .with_ttl(Duration::from_secs(300))
        .with_max_stale(Duration::from_millis(10));

        cache.get_role(1, &account).await.unwrap();
        assert!(
            cache.cache.get(&1).await.is_some(),
            "the seed lookup must cache the entry"
        );

        tokio::time::sleep(Duration::from_millis(50)).await;

        assert!(
            cache.cache.get(&1).await.is_none(),
            "an entry older than max_stale must not remain resident"
        );
    }

    #[tokio::test]
    async fn a_refreshed_entry_gets_a_fresh_max_stale_not_the_original_ones_remainder() {
        // A successful refetch of an already-resident (not yet moka-expired)
        // entry takes moka's *update* path, not create - so residency must be
        // re-derived there too, or a bucket looked up more than once counts
        // down from its first insert while `fetched_at` keeps resetting,
        // silently shrinking its real stale-if-error grace toward zero.
        let account = AccountId32::new([52u8; 32]);
        let cache = MembershipCache::new(StaticMembershipResolver::private(vec![(
            account.clone(),
            Role::Reader,
        )
            .into()]))
        .with_ttl(Duration::from_millis(50))
        .with_max_stale(Duration::from_millis(300));

        cache.get_role(1, &account).await.unwrap();

        // Past ttl (not fresh) but well inside max_stale (not yet
        // moka-expired), so this lookup refetches and *updates* the existing
        // entry rather than creating a new one.
        tokio::time::sleep(Duration::from_millis(100)).await;
        cache.get_role(1, &account).await.unwrap();

        // 350ms after the original insert: past the original create-based
        // boundary (0 + max_stale = 300ms) by a 50ms margin, but within the
        // refreshed one (100 + max_stale = 400ms) by the same margin. Only
        // reachable if the update above actually reset residency.
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(
            cache.cache.get(&1).await.is_some(),
            "a refresh must reset residency to a fresh max_stale, not leave the original \
             creation's expiration in place"
        );
    }

    #[tokio::test]
    async fn an_empty_member_set_expires_well_before_a_non_empty_one() {
        // A bucket that doesn't exist on chain resolves to an empty member
        // set exactly like a real, memberless one
        // (`provider-node/src/membership.rs:58-73`), and today both are
        // cached with the same lifetime as any other entry - the multiplier
        // that makes an unbounded map remotely driveable, since every id in
        // the `u64` space is a valid key. An empty result
        // must therefore go once its TTL lapses, rather than holding a slot
        // for the whole `max_stale` window a non-empty one earns.
        struct MixedResolver {
            account: AccountId32,
        }

        #[async_trait::async_trait]
        impl MembershipResolver for MixedResolver {
            async fn fetch_access(
                &self,
                bucket_id: BucketId,
            ) -> Result<BucketAccess, MembershipError> {
                Ok(BucketAccess::private(if bucket_id == 1 {
                    vec![] // "nonexistent" bucket
                } else {
                    vec![(self.account.clone(), Role::Reader).into()]
                }))
            }
        }

        let account = AccountId32::new([52u8; 32]);
        let cache = MembershipCache::new(MixedResolver {
            account: account.clone(),
        })
        .with_ttl(Duration::from_millis(10))
        .with_max_stale(Duration::from_secs(300));

        cache.get_role(1, &account).await.unwrap(); // empty set
        cache.get_role(2, &account).await.unwrap(); // real member

        tokio::time::sleep(Duration::from_millis(50)).await;

        assert!(
            cache.cache.get(&1).await.is_none(),
            "an empty member set must not outlive its TTL"
        );
        assert!(
            cache.cache.get(&2).await.is_some(),
            "a non-empty member set must stay resident to max_stale, well past the TTL"
        );
    }
}
