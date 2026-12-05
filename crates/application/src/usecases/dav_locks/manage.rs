//! LOCK, refresh, UNLOCK, discovery and release (RFC 4918 sections 9.10 and 9.11).

use std::time::Duration;

use rustdrive_domain::{
    Access, DavLock, LockDepth, LockScope, LockToken, Node, NodeId, NodeName, UploadTarget,
};

use super::check::{Reach, bearing, lock_conflict};
use crate::credentials::Principal;
use crate::error::AppError;
use crate::uow::Tx;
use crate::usecases::Services;
use crate::usecases::object_paths::{Resolved, authorize};
use crate::usecases::upload::{SimpleUpload, simple_upload};

/// The shortest lock: a `Timeout: Second-0` still gets one second.
const MIN_TIMEOUT: Duration = Duration::from_secs(1);

/// A LOCK request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockRequest {
    /// The client's `DAV:owner` element as XML text, returned on discovery.
    pub owner_info: Option<String>,
    pub scope: LockScope,
    pub depth: LockDepth,
    /// The timeout the client asked for; `None` for the longest allowed.
    pub timeout: Option<Duration>,
}

/// A lock found by discovery, with how far above the node it was taken (0 for the node's own
/// lock), so the interface can name its lock root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovered {
    pub lock: DavLock,
    pub levels_up: usize,
}

/// The lifetime of a lock: what the client asked for, within `[1 s, max]`.
fn lifetime(asked: Option<Duration>, max: Duration) -> Duration {
    asked.unwrap_or(max).min(max).max(MIN_TIMEOUT)
}

/// Locks `target` for `principal`. Needs write access (404 unreadable, 403 read-only). A
/// conflicting lock (RFC 4918 section 6.1, whoever holds it) is 423 `locked`. An unmapped URL
/// whose folder exists becomes an empty file first (a lock-null resource, section 7.3); a
/// missing folder on the way is 404 `not_found`.
pub async fn lock(
    s: &Services,
    principal: &Principal,
    target: &Resolved,
    req: LockRequest,
    max: Duration,
) -> Result<DavLock, AppError> {
    let node = match target {
        Resolved::Found(node) => node.clone(),
        Resolved::Missing { parent, missing } => {
            create_empty(s, principal, parent, missing).await?
        }
    };
    authorize(s, principal, &node, Access::Write, "dav.lock").await?;
    let ctx = &principal.ctx;
    let now = s.clock.now();
    let new = DavLock {
        tenant: ctx.tenant,
        token: LockToken::new(s.ids.next()),
        node: node.id,
        owner: ctx.subject.clone(),
        owner_info: req.owner_info,
        scope: req.scope,
        depth: req.depth,
        expires_at: now + lifetime(req.timeout, max),
    };
    let reach = Reach {
        inside: req.depth == LockDepth::Infinity,
        parent: false,
    };
    let mut tx = s.uow.begin().await?;
    lock_chain(tx.as_mut(), &node).await?;
    let found = bearing(tx.as_mut(), ctx.tenant, &Resolved::Found(node), reach, now).await?;
    if lock_conflict(&new, &found).is_some() {
        return Err(AppError::locked());
    }
    tx.dav_locks().insert(&new).await?;
    tx.commit().await?;
    Ok(new)
}

/// Locks the rows of `node` and its ancestors, drive root first, so two LOCKs on one branch
/// (the same node, or a node and its folder) decide one after the other on every node.
async fn lock_chain(tx: &mut dyn Tx, node: &Node) -> Result<(), AppError> {
    let mut chain = tx.tree().ancestors(node.tenant, node.id).await?;
    chain.push(node.id);
    for id in chain {
        tx.tree()
            .get_for_update(node.tenant, id)
            .await?
            .ok_or_else(AppError::not_found)?;
    }
    Ok(())
}

/// The empty file a LOCK on an unmapped URL creates in `parent`, through the upload use case
/// (so quotas, hooks, events and the folder's own locks apply).
async fn create_empty(
    s: &Services,
    principal: &Principal,
    parent: &Node,
    missing: &[NodeName],
) -> Result<Node, AppError> {
    let [name] = missing else {
        return Err(AppError::not_found());
    };
    authorize(s, principal, parent, Access::Write, "dav.lock").await?;
    let cmd = SimpleUpload {
        target: UploadTarget::NewFile {
            parent: parent.id,
            name: name.clone(),
        },
        mime_type: "application/octet-stream".to_owned(),
        body: Box::pin(futures::stream::empty()),
    };
    Ok(simple_upload(s, &principal.ctx, cmd).await?.node)
}

/// The caller's own live lock `token` bearing on `node`, if any.
async fn own_lock(
    tx: &mut dyn Tx,
    principal: &Principal,
    node: NodeId,
    token: &LockToken,
    s: &Services,
) -> Result<Option<DavLock>, AppError> {
    let locks = tx
        .dav_locks()
        .covering(principal.ctx.tenant, node, s.clock.now())
        .await?;
    Ok(locks.into_iter().find(|l| &l.token == token))
}

/// Extends the caller's lock `token` on `target` by the timeout asked for (capped at `max`).
/// `None` when no such live lock of the caller's bears on the node (`412`). The caller must
/// still be able to write the locked node.
pub async fn refresh(
    s: &Services,
    principal: &Principal,
    target: &Resolved,
    token: &str,
    timeout: Option<Duration>,
    max: Duration,
) -> Result<Option<DavLock>, AppError> {
    let (Resolved::Found(node), Ok(token)) = (target, LockToken::parse(token)) else {
        return Ok(None);
    };
    let mut tx = s.uow.begin().await?;
    let found = own_lock(tx.as_mut(), principal, node.id, &token, s).await?;
    let Some(mut lock) = found.filter(|l| l.owner == principal.ctx.subject) else {
        return Ok(None);
    };
    drop(tx);
    let locked = if lock.node == node.id {
        node.clone()
    } else {
        locked_node(s, principal, lock.node).await?
    };
    authorize(s, principal, &locked, Access::Write, "dav.lock").await?;
    lock.expires_at = s.clock.now() + lifetime(timeout, max);
    let mut tx = s.uow.begin().await?;
    if !tx
        .dav_locks()
        .refresh(lock.tenant, &lock.token, lock.expires_at)
        .await?
    {
        return Ok(None);
    }
    tx.commit().await?;
    Ok(Some(lock))
}

async fn locked_node(s: &Services, principal: &Principal, id: NodeId) -> Result<Node, AppError> {
    let mut tx = s.uow.begin().await?;
    let node = tx.tree().get(principal.ctx.tenant, id).await?;
    node.ok_or_else(AppError::not_found)
}

/// Removes lock `token` bearing on `target`. `false` when there is no such live lock there
/// (`409`); a lock someone else holds is 403 `forbidden` and stays; an unreadable node is 404.
pub async fn unlock(
    s: &Services,
    principal: &Principal,
    target: &Resolved,
    token: &str,
) -> Result<bool, AppError> {
    let (Resolved::Found(node), Ok(token)) = (target, LockToken::parse(token)) else {
        return Ok(false);
    };
    authorize(s, principal, node, Access::Read, "dav.unlock").await?;
    let mut tx = s.uow.begin().await?;
    let Some(lock) = own_lock(tx.as_mut(), principal, node.id, &token, s).await? else {
        return Ok(false);
    };
    if lock.owner != principal.ctx.subject {
        return Err(AppError::forbidden("the lock belongs to someone else"));
    }
    let deleted = tx.dav_locks().delete(lock.tenant, &lock.token).await?;
    tx.commit().await?;
    Ok(deleted)
}

/// The live locks covering `target` (its own and its ancestors' depth-infinity locks), for a
/// reader of the node. Nothing for a missing node.
pub async fn discover(
    s: &Services,
    principal: &Principal,
    target: &Resolved,
) -> Result<Vec<Discovered>, AppError> {
    let Resolved::Found(node) = target else {
        return Ok(Vec::new());
    };
    authorize(s, principal, node, Access::Read, "dav.propfind").await?;
    let tenant = principal.ctx.tenant;
    let mut tx = s.uow.begin().await?;
    let locks = tx
        .dav_locks()
        .covering(tenant, node.id, s.clock.now())
        .await?;
    if locks.is_empty() {
        return Ok(Vec::new());
    }
    let mut chain = tx.tree().ancestors(tenant, node.id).await?;
    chain.push(node.id);
    Ok(locks
        .into_iter()
        .map(|lock| {
            let at = chain.iter().position(|id| *id == lock.node);
            let levels_up = at.map_or(0, |i| chain.len() - 1 - i);
            Discovered { lock, levels_up }
        })
        .collect())
}

/// Deletes the caller's locks on `node` and inside its subtree, after a WebDAV DELETE or MOVE
/// of it (a lock does not move with its resource, RFC 4918 section 7.7). Someone else's lock
/// stays: the write use cases refused the change while it was live.
pub async fn release(s: &Services, principal: &Principal, node: NodeId) -> Result<(), AppError> {
    let ctx = &principal.ctx;
    let now = s.clock.now();
    let mut tx = s.uow.begin().await?;
    let mut locks = tx.dav_locks().covering(ctx.tenant, node, now).await?;
    locks.retain(|l| l.node == node);
    locks.extend(tx.dav_locks().inside(ctx.tenant, node, now).await?);
    for lock in locks.iter().filter(|l| l.owner == ctx.subject) {
        tx.dav_locks().delete(lock.tenant, &lock.token).await?;
    }
    tx.commit().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifetimes_stay_between_one_second_and_the_maximum() {
        let max = Duration::from_secs(3600);
        assert_eq!(lifetime(None, max), max);
        assert_eq!(lifetime(Some(Duration::from_secs(60)), max).as_secs(), 60);
        assert_eq!(lifetime(Some(Duration::from_secs(86_400)), max), max);
        assert_eq!(lifetime(Some(Duration::ZERO), max), MIN_TIMEOUT);
    }
}
