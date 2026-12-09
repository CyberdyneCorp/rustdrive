//! WebDAV locks over the shared `dav_locks` table (task 3.4, decision C14 of D-4a.6), so a lock
//! taken on one node is seen by every node and by the REST write use cases (`423`).
//! dav-server's in-memory lock system is never used: a lock held only in one process would let
//! another node's write through.
//!
//! [`RequestLocks`] is the `DavLockSystem` of one request, for its principal; every call goes
//! to `usecases::dav_locks` (resolution, authorization, conflict rules, timeouts capped at
//! `dav.max_lock_seconds`). dav-server parses the `If` header and asks [`DavLockSystem::check`]
//! about each token; it only learns "conflict" or "fine" from the lock system, so an error
//! that is not a lock conflict (an unreadable node, a foreign UNLOCK, an unavailable database)
//! is kept and [`RequestLocks::finish`] answers it instead of dav-server's `423`, `409` or
//! `412`: 404, 403, or 503. Authorization never fails open.
//!
//! A LOCK on an unmapped URL creates an empty file (RFC 4918 section 7.3). dav-server never
//! asks the lock system to check a LOCK, so the tokens of the request's `If` header (which
//! dav-server evaluates through [`DavLockSystem::check`] before calling `lock`) are kept and
//! must hold the folder's locks, as for any new member. dav-server only learns of a lock-null
//! resource after `lock`, and when its own step after that fails (an `If-None-Match: *`, the
//! filesystem's open) it unlocks again: then the file this request created is removed too.
//!
//! Timeouts: dav-server caps a requested `Timeout` at 600 s for exclusive and 86400 s for
//! shared locks before asking; the use case then caps at `dav.max_lock_seconds`, and a request
//! without one gets that maximum.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use dav_server::davpath::DavPath;
use dav_server::ls::{DavLock as WireLock, DavLockSystem, LsFuture};
use rustdrive_application::credentials::Principal;
use rustdrive_application::usecases::dav_locks::{self, Discovered, LockRequest};
use rustdrive_application::usecases::object_paths::Resolved;
use rustdrive_application::{AppError, ErrorCode, Services};
use rustdrive_domain::{DavLock, LockDepth, LockScope, NodeId, Timestamp};
use xmltree::{Element, EmitterConfig, Namespace};

use crate::handler::{DavGateway, error_response};

/// The longest `DAV:owner` element kept (the `dav_locks.owner_info` check); a longer one is
/// dropped from the stored lock.
const MAX_OWNER_BYTES: usize = 4096;

/// The lock system of one request.
#[derive(Clone)]
pub struct RequestLocks {
    inner: Arc<Inner>,
}

struct Inner {
    services: Arc<Services>,
    principal: Principal,
    max: Duration,
    /// The first error that was not a lock conflict; it becomes the response.
    failure: Mutex<Option<AppError>>,
    /// The node at each path this request resolved, so the locks of a node that a DELETE or
    /// MOVE took away from its path can still be released.
    seen: Mutex<HashMap<Vec<u8>, NodeId>>,
    /// The state tokens of the request's `If` header that dav-server asked about.
    tokens: Mutex<Vec<String>>,
    /// The lock taken on the empty file this request's LOCK created, and that file.
    created: Mutex<Option<(String, NodeId)>>,
}

/// `mutex`'s value, even after a panic elsewhere (every value here stays consistent).
fn guard<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl fmt::Debug for RequestLocks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestLocks")
            .field("subject", &self.inner.principal.ctx.subject)
            .finish_non_exhaustive()
    }
}

impl RequestLocks {
    /// The locks of `principal`'s request, through `services` (those of its tenant's shard).
    pub fn new(gateway: &DavGateway, services: Arc<Services>, principal: &Principal) -> Self {
        Self {
            inner: Arc::new(Inner {
                services,
                principal: principal.clone(),
                max: Duration::from_secs(gateway.settings.max_lock_seconds),
                failure: Mutex::new(None),
                seen: Mutex::new(HashMap::new()),
                tokens: Mutex::new(Vec::new()),
                created: Mutex::new(None),
            }),
        }
    }

    /// The lock system to hand dav-server.
    pub fn system(&self) -> Box<dyn DavLockSystem> {
        Box::new(self.clone())
    }

    /// dav-server's response, unless a lock-system call failed for another reason than a
    /// conflict: then that error's response.
    pub fn finish(&self, res: Response) -> Response {
        let failure = guard(&self.inner.failure).take();
        failure.map_or(res, |err| failure_response(&err))
    }

    fn fail(&self, err: AppError) {
        guard(&self.inner.failure).get_or_insert(err);
    }

    /// dav-server's "refused" for `err`: a lock conflict stays its `423`, anything else is
    /// kept for [`Self::finish`].
    fn refuse(&self, err: AppError, path: &DavPath) -> WireLock {
        if err.code() != ErrorCode::Locked {
            self.fail(err);
        }
        placeholder(path)
    }

    fn services(&self) -> &Services {
        &self.inner.services
    }

    fn principal(&self) -> &Principal {
        &self.inner.principal
    }

    /// What `path` names; records a node found there.
    async fn target(&self, path: &DavPath) -> Result<Option<Resolved>, AppError> {
        let text = std::str::from_utf8(path.as_bytes()).map_err(|_| AppError::not_found())?;
        let target = dav_locks::resolve(self.services(), self.principal(), text).await?;
        if let Some(Resolved::Found(node)) = &target {
            guard(&self.inner.seen).insert(path.as_bytes().to_vec(), node.id);
        }
        Ok(target)
    }

    /// The node to look at: `None` for the bucket list and for a path that leads nowhere
    /// readable (nothing there is locked; the filesystem answers the request).
    async fn node_target(&self, path: &DavPath) -> Result<Option<Resolved>, AppError> {
        match self.target(path).await {
            Err(err) if err.code() == ErrorCode::NotFound => Ok(None),
            other => other,
        }
    }

    async fn lock_at(&self, path: &DavPath, mut req: LockRequest) -> Result<DavLock, AppError> {
        let Some(target) = self.target(path).await? else {
            return Err(AppError::forbidden("the bucket list cannot be locked"));
        };
        let missing = matches!(target, Resolved::Missing { .. });
        if missing && path.is_collection() {
            return Err(AppError::conflict(
                "a lock-null resource is a file, not a collection",
            ));
        }
        req.tokens.clone_from(&guard(&self.inner.tokens));
        let (s, p) = (self.services(), self.principal());
        let lock = dav_locks::lock(s, p, &target, req, self.inner.max).await?;
        if missing {
            *guard(&self.inner.created) = Some((lock.token.to_string(), lock.node));
        }
        Ok(lock)
    }

    async fn unlock_at(&self, path: &DavPath, token: &str) -> Result<bool, AppError> {
        let Some(target) = self.target(path).await? else {
            return Ok(false);
        };
        let (s, p) = (self.services(), self.principal());
        let unlocked = dav_locks::unlock(s, p, &target, token).await?;
        let created = guard(&self.inner.created).take_if(|(t, _)| t == token);
        if let Some((_, node)) = created.filter(|_| unlocked) {
            dav_locks::discard(s, p, node).await?;
        }
        Ok(unlocked)
    }

    async fn refresh_at(
        &self,
        path: &DavPath,
        token: &str,
        timeout: Option<Duration>,
    ) -> Result<Option<DavLock>, AppError> {
        let Some(target) = self.target(path).await? else {
            return Ok(None);
        };
        let (s, p) = (self.services(), self.principal());
        dav_locks::refresh(s, p, &target, token, timeout, self.inner.max).await
    }

    /// `Ok` when the request may write `path` (`deep`: its subtree and its folder's membership
    /// too) presenting `tokens`; the blocking lock otherwise.
    async fn write_check(
        &self,
        path: &DavPath,
        deep: bool,
        tokens: &[String],
    ) -> Result<Option<DavLock>, AppError> {
        let Some(target) = self.node_target(path).await? else {
            return Ok(None);
        };
        dav_locks::conflicting(self.services(), self.principal(), &target, deep, tokens).await
    }

    /// Whether one of `tokens` names a live lock on `path` (an `If` header state token).
    async fn token_check(&self, path: &DavPath, tokens: &[String]) -> Result<bool, AppError> {
        guard(&self.inner.tokens).extend_from_slice(tokens);
        let Some(target) = self.node_target(path).await? else {
            return Ok(false);
        };
        dav_locks::token_names_lock(self.services(), self.principal(), &target, tokens).await
    }

    async fn discover_at(&self, path: &DavPath) -> Result<Vec<Discovered>, AppError> {
        let Some(target) = self.node_target(path).await? else {
            return Ok(Vec::new());
        };
        match dav_locks::discover(self.services(), self.principal(), &target).await {
            Err(err) if err.code() == ErrorCode::NotFound => Ok(Vec::new()),
            found => found,
        }
    }

    /// The node that was at `path` in this request, or is there now.
    async fn node_at(&self, path: &DavPath) -> Result<Option<NodeId>, AppError> {
        let seen = guard(&self.inner.seen).get(path.as_bytes()).copied();
        if seen.is_some() {
            return Ok(seen);
        }
        Ok(match self.node_target(path).await? {
            Some(Resolved::Found(node)) => Some(node.id),
            _ => None,
        })
    }

    async fn release_at(&self, path: &DavPath) -> Result<(), AppError> {
        let Some(node) = self.node_at(path).await? else {
            return Ok(());
        };
        dav_locks::release(self.services(), self.principal(), node).await
    }
}

/// The response for a failure kept from a lock-system call: a `409` for a conflict (a LOCK on
/// an unmapped URL under a missing folder, or ending in `/`), the shared mapping otherwise.
fn failure_response(err: &AppError) -> Response {
    if err.code() == ErrorCode::Conflict {
        return (StatusCode::CONFLICT, err.detail().to_owned()).into_response();
    }
    error_response(err)
}

/// The lock dav-server shows: its token, root, owner element and the time left.
fn wire(lock: &DavLock, root: DavPath, owner: Option<Element>, now: Timestamp) -> WireLock {
    let left = u64::try_from((lock.expires_at - now).whole_seconds()).unwrap_or(0);
    WireLock {
        token: lock.token.to_string(),
        path: Box::new(root),
        principal: Some(lock.owner.to_string()),
        owner: owner.map(Box::new),
        timeout_at: Some(SystemTime::from(lock.expires_at)),
        timeout: Some(Duration::from_secs(left)),
        shared: lock.scope == LockScope::Shared,
        deep: lock.depth == LockDepth::Infinity,
    }
}

/// What dav-server gets for "refused" when no actual lock is to blame; it only looks at
/// whether the answer is a refusal.
fn placeholder(path: &DavPath) -> WireLock {
    WireLock {
        token: String::new(),
        path: Box::new(path.clone()),
        principal: None,
        owner: None,
        timeout_at: None,
        timeout: None,
        shared: false,
        deep: false,
    }
}

/// `path`'s ancestor `levels` up (the lock root of a lock taken there), never above `/`.
fn ancestor(path: &DavPath, levels: usize) -> DavPath {
    let depth = path
        .as_bytes()
        .split(|&b| b == b'/')
        .filter(|s| !s.is_empty())
        .count();
    (0..levels.min(depth)).fold(path.clone(), |p, _| p.parent())
}

/// The `DAV:owner` element as stored text, if it fits. dav-server renames the element `D:owner`
/// without declaring `D`, which a request in the default namespace (`<lockinfo xmlns="DAV:">`,
/// as litmus and neon send) never declared either; the declaration is added here, or the stored
/// text would not parse back and discovery would lose the owner.
fn owner_xml(owner: &Element) -> Option<String> {
    let mut owner = owner.clone();
    if let (Some(prefix), Some(uri)) = (owner.prefix.clone(), owner.namespace.clone()) {
        owner
            .namespaces
            .get_or_insert_with(Namespace::empty)
            .force_put(prefix, uri);
    }
    let mut out = Vec::new();
    let config = EmitterConfig::new().write_document_declaration(false);
    owner.write_with_config(&mut out, config).ok()?;
    let text = String::from_utf8(out).ok()?;
    (text.len() <= MAX_OWNER_BYTES).then_some(text)
}

fn parse_owner(xml: &str) -> Option<Element> {
    Element::parse(xml.as_bytes()).ok()
}

fn now(services: &Services) -> Timestamp {
    services.clock.now()
}

fn boxed<'a, T>(fut: impl Future<Output = T> + Send + 'a) -> LsFuture<'a, T> {
    Box::pin(fut)
}

impl DavLockSystem for RequestLocks {
    fn lock(
        &'_ self,
        path: &DavPath,
        _principal: Option<&str>,
        owner: Option<&Element>,
        timeout: Option<Duration>,
        shared: bool,
        deep: bool,
    ) -> LsFuture<'_, Result<WireLock, WireLock>> {
        let path = path.clone();
        let owner = owner.cloned();
        boxed(async move {
            let req = LockRequest {
                owner_info: owner.as_ref().and_then(owner_xml),
                scope: if shared {
                    LockScope::Shared
                } else {
                    LockScope::Exclusive
                },
                depth: if deep {
                    LockDepth::Infinity
                } else {
                    LockDepth::Zero
                },
                timeout,
                tokens: Vec::new(),
            };
            match self.lock_at(&path, req).await {
                Ok(lock) => Ok(wire(&lock, path, owner, now(self.services()))),
                Err(err) => Err(self.refuse(err, &path)),
            }
        })
    }

    fn unlock(&'_ self, path: &DavPath, token: &str) -> LsFuture<'_, Result<(), ()>> {
        let (path, token) = (path.clone(), token.to_owned());
        boxed(async move {
            match self.unlock_at(&path, &token).await {
                Ok(true) => Ok(()),
                Ok(false) => Err(()),
                Err(err) => {
                    self.fail(err);
                    Err(())
                }
            }
        })
    }

    fn refresh(
        &'_ self,
        path: &DavPath,
        token: &str,
        timeout: Option<Duration>,
    ) -> LsFuture<'_, Result<WireLock, ()>> {
        let (path, token) = (path.clone(), token.to_owned());
        boxed(async move {
            match self.refresh_at(&path, &token, timeout).await {
                Ok(Some(lock)) => {
                    let owner = lock.owner_info.as_deref().and_then(parse_owner);
                    Ok(wire(&lock, path, owner, now(self.services())))
                }
                Ok(None) => Err(()),
                Err(err) => {
                    self.fail(err);
                    Err(())
                }
            }
        })
    }

    fn check(
        &'_ self,
        path: &DavPath,
        _principal: Option<&str>,
        ignore_principal: bool,
        deep: bool,
        submitted_tokens: &[String],
    ) -> LsFuture<'_, Result<(), WireLock>> {
        let path = path.clone();
        let tokens = submitted_tokens.to_vec();
        boxed(async move {
            // dav-server ignores the principal only to evaluate an `If` header state token.
            let checked = if ignore_principal {
                self.token_check(&path, &tokens)
                    .await
                    .map(|named| (!named).then(|| placeholder(&path)))
            } else {
                let blocking = self.write_check(&path, deep, &tokens).await;
                let now = now(self.services());
                blocking.map(|l| l.map(|l| wire(&l, path.clone(), None, now)))
            };
            match checked {
                Ok(None) => Ok(()),
                Ok(Some(blocking)) => Err(blocking),
                Err(err) => Err(self.refuse(err, &path)),
            }
        })
    }

    fn discover(&'_ self, path: &DavPath) -> LsFuture<'_, Vec<WireLock>> {
        let path = path.clone();
        boxed(async move {
            let found = match self.discover_at(&path).await {
                Ok(found) => found,
                Err(err) => {
                    self.fail(err);
                    return Vec::new();
                }
            };
            let now = now(self.services());
            found
                .into_iter()
                .map(|d| {
                    let owner = d.lock.owner_info.as_deref().and_then(parse_owner);
                    wire(&d.lock, ancestor(&path, d.levels_up), owner, now)
                })
                .collect()
        })
    }

    fn delete(&'_ self, path: &DavPath) -> LsFuture<'_, Result<(), ()>> {
        let path = path.clone();
        boxed(async move {
            // The DELETE or MOVE has happened; a lock left behind only expires later.
            if let Err(err) = self.release_at(&path).await {
                tracing::warn!(error = %err, "releasing webdav locks failed");
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_elements_survive_storage() {
        let lockinfo = br#"<D:lockinfo xmlns:D="DAV:"><D:owner><D:href>mailto:a@example.com</D:href></D:owner></D:lockinfo>"#;
        let tree = Element::parse(&lockinfo[..]).unwrap();
        let mut owner = tree.get_child("owner").unwrap().clone();
        owner.prefix = Some("D".to_owned());
        let stored = owner_xml(&owner).unwrap();
        let back = parse_owner(&stored).unwrap();
        assert_eq!(back.name, "owner");
        let href = back.get_child("href").unwrap();
        assert_eq!(href.get_text().as_deref(), Some("mailto:a@example.com"));
    }

    /// litmus `locks/discover`: the owner of a lock taken in the default namespace came back
    /// empty, because the stored `<D:owner xmlns="DAV:">` left `D` unbound.
    #[test]
    fn owner_elements_in_the_default_namespace_survive_storage() {
        let lockinfo = br"<lockinfo xmlns='DAV:'><owner>litmus test suite</owner></lockinfo>";
        let tree = Element::parse(&lockinfo[..]).unwrap();
        let mut owner = tree.get_child("owner").unwrap().clone();
        owner.prefix = Some("D".to_owned()); // what dav-server's LOCK handler does
        let stored = owner_xml(&owner).unwrap();
        let back = parse_owner(&stored).expect("the stored owner parses");
        assert_eq!(back.name, "owner");
        assert_eq!(back.namespace.as_deref(), Some("DAV:"));
        assert_eq!(back.get_text().as_deref(), Some("litmus test suite"));
    }

    #[test]
    fn an_oversized_owner_is_not_stored() {
        let mut owner = Element::new("owner");
        owner
            .children
            .push(xmltree::XMLNode::Text("x".repeat(MAX_OWNER_BYTES)));
        assert!(owner_xml(&owner).is_none());
    }

    #[test]
    fn lock_roots_never_climb_above_the_root() {
        let mut path = DavPath::new("/dav/team/docs/a.txt").unwrap();
        path.set_prefix("/dav").unwrap();
        let root = |levels| ancestor(&path, levels).with_prefix().as_url_string();
        assert_eq!(root(0), "/dav/team/docs/a.txt");
        assert_eq!(root(2), "/dav/team/");
        assert_eq!(root(9), "/dav/");
    }
}
