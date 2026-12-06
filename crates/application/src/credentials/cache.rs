//! The per-node caches of the credential authenticator (decisions C2 and C4 of D-4a.6).
//!
//! - [`CredentialCache`]: credentials already looked up, for `access_keys.cache_seconds`. An S3
//!   key is cached by key ID with its opened secret (so a request needs neither the database
//!   nor the KMS); an app password by key ID and the SHA-256 of the presented password (so a
//!   mount does not run Argon2id per request, and a wrong password never hits a right entry).
//!   Revocation evicts a tenant's entries on every node ([`super::revocation`]). Expiry is
//!   checked on every hit by the authenticator, never cached.
//! - [`CachedRoleDirectory`]: a user's roles per tenant for 60 seconds. Failures are never
//!   cached, so an outage is never remembered as "no roles".
//!
//! A lookup that was in flight while the cache was evicted does not store its answer: it may
//! predate the revocation. Every eviction bumps a generation, and [`CredentialCache::put`]
//! stores only under the generation read before the lookup started (the decision cache's
//! rule, `authz::cache`).

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rustdrive_domain::{Credential, CredentialSecret, KeyId, SubjectId, TenantId};

use crate::error::AppError;
use crate::ports::{RoleDirectory, RoleGrant};

/// Entries per cache; a full cache drops its expired entries, then everything.
const MAX_ENTRIES: usize = 4096;

/// How long a user's roles are reused (decision C2).
pub const ROLE_TTL: Duration = Duration::from_mins(1);

/// What a cache entry is for.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum Slot {
    /// An S3 access key.
    S3(KeyId),
    /// An app password, with the SHA-256 of the password that was verified.
    Basic(KeyId, [u8; 32]),
}

impl fmt::Debug for Slot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Slot::S3(key) => write!(f, "Slot::S3({key})"),
            Slot::Basic(key, _) => write!(f, "Slot::Basic({key}, ..)"),
        }
    }
}

/// A credential that was found (and, for an app password, verified).
#[derive(Clone)]
pub struct Verified {
    pub credential: Credential,
    /// The opened S3 secret; `None` for an app password.
    pub secret: Option<CredentialSecret>,
}

impl fmt::Debug for Verified {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Verified")
            .field("credential", &self.credential)
            .finish_non_exhaustive()
    }
}

struct Entry {
    verified: Verified,
    at: Instant,
}

#[derive(Default)]
struct State {
    entries: HashMap<Slot, Entry>,
    /// When this node last wrote each key's `last_used_at`.
    touched: HashMap<KeyId, Instant>,
    generation: u64,
}

/// Verified credentials of one node. Cheap to share through an `Arc`.
pub struct CredentialCache {
    ttl: Duration,
    state: Mutex<State>,
}

impl fmt::Debug for CredentialCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialCache")
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

impl CredentialCache {
    /// Entries live `ttl`; `Duration::ZERO` caches nothing.
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            state: Mutex::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The generation to pass to [`Self::put`]; read it before the lookup.
    pub fn generation(&self) -> u64 {
        self.state().generation
    }

    /// The live entry of `slot`.
    pub fn get(&self, slot: &Slot) -> Option<Verified> {
        let mut state = self.state();
        let entry = state.entries.get(slot)?;
        if entry.at.elapsed() < self.ttl {
            return Some(entry.verified.clone());
        }
        state.entries.remove(slot);
        None
    }

    /// Caches `verified` under `slot`, unless the cache was evicted since `generation`.
    pub fn put(&self, generation: u64, slot: Slot, verified: Verified) {
        let mut state = self.state();
        if self.ttl.is_zero() || state.generation != generation {
            return;
        }
        if state.entries.len() >= MAX_ENTRIES {
            let ttl = self.ttl;
            state.entries.retain(|_, e| e.at.elapsed() < ttl);
            if state.entries.len() >= MAX_ENTRIES {
                state.entries.clear();
            }
        }
        let at = Instant::now();
        state.entries.insert(slot, Entry { verified, at });
    }

    /// Drops every entry of `tenants` (a credential of theirs was revoked).
    pub fn evict_tenants(&self, tenants: &[TenantId]) {
        let mut state = self.state();
        state.generation += 1;
        state
            .entries
            .retain(|_, e| !tenants.contains(&e.verified.credential.tenant));
    }

    /// Drops everything (the revocations since the last look are unknown).
    pub fn evict_all(&self) {
        let mut state = self.state();
        state.generation += 1;
        state.entries.clear();
    }

    /// Whether this node should write `key`'s `last_used_at` now: true at most once per
    /// `every` per key. The database applies the same throttle across nodes (decision C5).
    pub fn due_for_touch(&self, key: &KeyId, every: Duration) -> bool {
        let mut state = self.state();
        let now = Instant::now();
        if state.touched.len() >= MAX_ENTRIES {
            state.touched.retain(|_, at| at.elapsed() < every);
        }
        match state.touched.get(key) {
            Some(at) if at.elapsed() < every => false,
            _ => {
                state.touched.insert(key.clone(), now);
                true
            }
        }
    }
}

/// A [`RoleDirectory`] decorator remembering answers for [`ROLE_TTL`].
pub struct CachedRoleDirectory {
    inner: Arc<dyn RoleDirectory>,
    ttl: Duration,
    entries: Mutex<HashMap<(TenantId, SubjectId), (RoleGrant, Instant)>>,
}

impl fmt::Debug for CachedRoleDirectory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CachedRoleDirectory")
            .field("inner", &self.inner)
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

impl CachedRoleDirectory {
    pub fn new(inner: Arc<dyn RoleDirectory>) -> Self {
        Self::with_ttl(inner, ROLE_TTL)
    }

    pub fn with_ttl(inner: Arc<dyn RoleDirectory>, ttl: Duration) -> Self {
        Self {
            inner,
            ttl,
            entries: Mutex::default(),
        }
    }

    fn entries(&self) -> MutexGuard<'_, HashMap<(TenantId, SubjectId), (RoleGrant, Instant)>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait]
impl RoleDirectory for CachedRoleDirectory {
    async fn roles_of(&self, tenant: TenantId, subject: &SubjectId) -> Result<RoleGrant, AppError> {
        let key = (tenant, subject.clone());
        if let Some((grant, at)) = self.entries().get(&key)
            && at.elapsed() < self.ttl
        {
            return Ok(grant.clone());
        }
        let grant = self.inner.roles_of(tenant, subject).await?;
        let mut entries = self.entries();
        if entries.len() >= MAX_ENTRIES {
            entries.clear();
        }
        entries.insert(key, (grant.clone(), Instant::now()));
        Ok(grant)
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{CredentialKind, Role};
    use uuid::Uuid;

    use super::*;
    use crate::error::ErrorCode;
    use crate::fakes::FakeRoleDirectory;

    const T: TenantId = TenantId::from_uuid(Uuid::from_u128(1));
    const OTHER: TenantId = TenantId::from_uuid(Uuid::from_u128(2));

    fn verified(tenant: TenantId, seed: u8) -> Verified {
        Verified {
            credential: Credential {
                key_id: KeyId::generate(&[seed; KeyId::RANDOM_BYTES]),
                tenant,
                subject: SubjectId::new("alice"),
                kind: CredentialKind::S3,
                label: "k".into(),
                read_only: false,
                root: None,
                expires_at: None,
                created_at: time::OffsetDateTime::UNIX_EPOCH,
                last_used_at: None,
            },
            secret: Some(CredentialSecret::presented("s")),
        }
    }

    fn slot(v: &Verified) -> Slot {
        Slot::S3(v.credential.key_id.clone())
    }

    #[test]
    fn entries_live_their_ttl() {
        let cache = CredentialCache::new(Duration::from_millis(30));
        let v = verified(T, 1);
        cache.put(cache.generation(), slot(&v), v.clone());
        assert!(cache.get(&slot(&v)).is_some());
        std::thread::sleep(Duration::from_millis(40));
        assert!(cache.get(&slot(&v)).is_none());
        let off = CredentialCache::new(Duration::ZERO);
        off.put(off.generation(), slot(&v), v.clone());
        assert!(off.get(&slot(&v)).is_none(), "a zero TTL caches nothing");
    }

    #[test]
    fn a_password_entry_answers_its_own_password_only() {
        let cache = CredentialCache::new(Duration::from_mins(1));
        let v = verified(T, 1);
        let key = v.credential.key_id.clone();
        cache.put(cache.generation(), Slot::Basic(key.clone(), [1; 32]), v);
        assert!(cache.get(&Slot::Basic(key.clone(), [1; 32])).is_some());
        assert!(cache.get(&Slot::Basic(key.clone(), [2; 32])).is_none());
        assert!(cache.get(&Slot::S3(key)).is_none());
    }

    #[test]
    fn eviction_is_per_tenant_and_blocks_older_lookups() {
        let cache = CredentialCache::new(Duration::from_mins(1));
        let (mine, theirs) = (verified(T, 1), verified(OTHER, 2));
        let before = cache.generation();
        cache.put(before, slot(&mine), mine.clone());
        cache.put(before, slot(&theirs), theirs.clone());
        cache.evict_tenants(&[T]);
        assert!(cache.get(&slot(&mine)).is_none());
        assert!(cache.get(&slot(&theirs)).is_some());
        cache.put(before, slot(&mine), mine.clone());
        assert!(
            cache.get(&slot(&mine)).is_none(),
            "looked up before the eviction"
        );
        cache.put(cache.generation(), slot(&mine), mine.clone());
        assert!(cache.get(&slot(&mine)).is_some());
        cache.evict_all();
        assert!(cache.get(&slot(&mine)).is_none() && cache.get(&slot(&theirs)).is_none());
    }

    #[test]
    fn last_used_is_due_once_per_interval() {
        let cache = CredentialCache::new(Duration::from_mins(1));
        let key = KeyId::generate(&[1; KeyId::RANDOM_BYTES]);
        let every = Duration::from_millis(30);
        assert!(cache.due_for_touch(&key, every));
        assert!(!cache.due_for_touch(&key, every));
        std::thread::sleep(Duration::from_millis(40));
        assert!(cache.due_for_touch(&key, every));
    }

    #[test]
    fn slots_do_not_print_password_digests() {
        let key = KeyId::generate(&[1; KeyId::RANDOM_BYTES]);
        let text = format!("{:?}", Slot::Basic(key, [0xAB; 32]));
        assert!(!text.contains("171"), "{text}");
    }

    #[tokio::test]
    async fn roles_are_reused_and_failures_are_not() {
        let inner = Arc::new(FakeRoleDirectory::default());
        let cached = CachedRoleDirectory::new(inner.clone());
        let alice = SubjectId::new("alice");
        let first = cached.roles_of(T, &alice).await.unwrap();
        assert!(first.roles.contains(&Role::Member));
        inner.set(T, "alice", &[Role::Guest]);
        assert_eq!(cached.roles_of(T, &alice).await.unwrap(), first, "cached");

        let fresh = CachedRoleDirectory::with_ttl(inner.clone(), Duration::ZERO);
        let now = fresh.roles_of(T, &alice).await.unwrap();
        assert_eq!(now.roles.into_iter().collect::<Vec<_>>(), [Role::Guest]);

        inner.go_down();
        let bob = SubjectId::new("bob");
        let err = cached.roles_of(T, &bob).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unavailable);
        assert!(cached.entries().get(&(T, bob)).is_none(), "not cached");
    }
}
