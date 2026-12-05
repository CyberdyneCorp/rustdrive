//! Which locks bear on a WebDAV request, and whether it holds them (RFC 4918 sections 6, 7
//! and 10.4).
//!
//! The write use cases already refuse a write under someone else's lock; these checks add what
//! only WebDAV has: the lock owner must present the lock token too, and an `If` header state
//! token is true only when it names a live lock on the resource.

use rustdrive_domain::{DavLock, LockScope, TenantId, Timestamp};

use crate::credentials::Principal;
use crate::error::AppError;
use crate::uow::Tx;
use crate::usecases::Services;
use crate::usecases::object_paths::Resolved;

/// How far beyond the node's own and covering locks to look.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Reach {
    /// The locks inside the node's subtree (a deep write, or a depth-infinity lock).
    pub inside: bool,
    /// The locks on the node's folder itself: removing a member changes the folder's
    /// membership, which a depth-0 lock on it protects (RFC 4918 section 7).
    pub parent: bool,
}

/// The unexpired locks bearing on a request at `target`.
#[derive(Debug, Default)]
pub(super) struct Bearing {
    /// The node's own locks and its ancestors' depth-infinity locks; for a missing node, its
    /// folder's locks (creating a member changes the folder's membership).
    pub covering: Vec<DavLock>,
    /// Locks inside the node's subtree, whatever their depth.
    pub inside: Vec<DavLock>,
}

pub(super) async fn bearing(
    tx: &mut dyn Tx,
    tenant: TenantId,
    target: &Resolved,
    reach: Reach,
    at: Timestamp,
) -> Result<Bearing, AppError> {
    let node = match target {
        Resolved::Missing { parent, .. } => {
            let covering = tx.dav_locks().covering(tenant, parent.id, at).await?;
            return Ok(Bearing {
                covering,
                inside: Vec::new(),
            });
        }
        Resolved::Found(node) => node,
    };
    let mut found = Bearing {
        covering: tx.dav_locks().covering(tenant, node.id, at).await?,
        inside: Vec::new(),
    };
    if reach.inside {
        found.inside = tx.dav_locks().inside(tenant, node.id, at).await?;
    }
    if let Some(parent) = node.parent.filter(|_| reach.parent) {
        let on_parent = tx.dav_locks().covering(tenant, parent, at).await?;
        found
            .covering
            .extend(on_parent.into_iter().filter(|l| l.node == parent));
    }
    Ok(found)
}

/// The first lock in `bearing` the request does not hold, if that blocks it: any lock inside
/// the subtree, any exclusive lock, or a shared lock when the request holds none of the
/// shared locks covering the node.
fn unheld(bearing: &Bearing, held: impl Fn(&DavLock) -> bool) -> Option<DavLock> {
    let blocking = bearing.inside.iter().find(|l| !held(l)).or_else(|| {
        bearing
            .covering
            .iter()
            .find(|l| l.scope == LockScope::Exclusive && !held(l))
    });
    if let Some(lock) = blocking {
        return Some(lock.clone());
    }
    if bearing.covering.iter().any(&held) {
        return None;
    }
    bearing.covering.first().cloned()
}

/// Whether a lock `new` would conflict with one already bearing on its node: an exclusive
/// lock conflicts with every other lock, a shared lock with exclusive ones, whoever holds them.
pub(super) fn lock_conflict(new: &DavLock, bearing: &Bearing) -> Option<DavLock> {
    bearing
        .covering
        .iter()
        .chain(&bearing.inside)
        .find(|l| new.scope == LockScope::Exclusive || l.scope == LockScope::Exclusive)
        .cloned()
}

/// The lock blocking a WebDAV write to `target` by `principal` presenting `tokens`, if any. A
/// lock is held when its token is presented by its owner. `deep` is a write that changes the
/// subtree and the folder's membership (DELETE, the source and destination of MOVE and COPY).
pub async fn conflicting(
    s: &Services,
    principal: &Principal,
    target: &Resolved,
    deep: bool,
    tokens: &[String],
) -> Result<Option<DavLock>, AppError> {
    let reach = Reach {
        inside: deep,
        parent: deep,
    };
    let mut tx = s.uow.begin().await?;
    let found = bearing(
        tx.as_mut(),
        principal.ctx.tenant,
        target,
        reach,
        s.clock.now(),
    )
    .await?;
    drop(tx);
    let subject = &principal.ctx.subject;
    Ok(unheld(&found, |l| {
        &l.owner == subject && tokens.iter().any(|t| t == l.token.as_str())
    }))
}

/// Whether one of `tokens` names a live lock bearing on `target` (an `If` header state token,
/// RFC 4918 section 10.4.8): a stale or unrelated token is false.
pub async fn token_names_lock(
    s: &Services,
    principal: &Principal,
    target: &Resolved,
    tokens: &[String],
) -> Result<bool, AppError> {
    let mut tx = s.uow.begin().await?;
    let reach = Reach::default();
    let found = bearing(
        tx.as_mut(),
        principal.ctx.tenant,
        target,
        reach,
        s.clock.now(),
    )
    .await?;
    drop(tx);
    Ok(found
        .covering
        .iter()
        .any(|l| tokens.iter().any(|t| t == l.token.as_str())))
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{LockDepth, LockToken, NodeId, SubjectId};
    use uuid::Uuid;

    use super::*;

    fn lock(n: u128, owner: &str, scope: LockScope) -> DavLock {
        DavLock {
            tenant: TenantId::from_uuid(Uuid::from_u128(1)),
            token: LockToken::new(Uuid::from_u128(n)),
            node: NodeId::from_uuid(Uuid::from_u128(9)),
            owner: SubjectId::new(owner),
            owner_info: None,
            scope,
            depth: LockDepth::Zero,
            expires_at: Timestamp::UNIX_EPOCH,
        }
    }

    fn held_by_token(t: &DavLock) -> impl Fn(&DavLock) -> bool + '_ {
        move |l| l.token == t.token
    }

    #[test]
    fn nothing_bearing_blocks_nothing() {
        assert!(unheld(&Bearing::default(), |_| false).is_none());
    }

    #[test]
    fn an_exclusive_lock_blocks_unless_held() {
        let ex = lock(1, "alice", LockScope::Exclusive);
        let bearing = Bearing {
            covering: vec![ex.clone()],
            inside: Vec::new(),
        };
        assert_eq!(unheld(&bearing, |_| false), Some(ex.clone()));
        assert!(unheld(&bearing, held_by_token(&ex)).is_none());
    }

    #[test]
    fn holding_one_shared_lock_is_enough() {
        let a = lock(1, "alice", LockScope::Shared);
        let b = lock(2, "bob", LockScope::Shared);
        let bearing = Bearing {
            covering: vec![a.clone(), b],
            inside: Vec::new(),
        };
        assert!(unheld(&bearing, |_| false).is_some());
        assert!(unheld(&bearing, held_by_token(&a)).is_none());
    }

    #[test]
    fn every_lock_inside_must_be_held() {
        let inner = lock(1, "alice", LockScope::Shared);
        let bearing = Bearing {
            covering: Vec::new(),
            inside: vec![inner.clone()],
        };
        assert_eq!(unheld(&bearing, |_| false), Some(inner));
    }

    #[test]
    fn exclusive_conflicts_with_anything_and_shared_only_with_exclusive() {
        let shared = Bearing {
            covering: vec![lock(1, "alice", LockScope::Shared)],
            inside: Vec::new(),
        };
        assert!(lock_conflict(&lock(2, "bob", LockScope::Shared), &shared).is_none());
        assert!(lock_conflict(&lock(2, "alice", LockScope::Exclusive), &shared).is_some());
        let exclusive = Bearing {
            covering: Vec::new(),
            inside: vec![lock(1, "alice", LockScope::Exclusive)],
        };
        assert!(lock_conflict(&lock(2, "alice", LockScope::Shared), &exclusive).is_some());
    }
}
