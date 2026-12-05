//! WebDAV locks (`dav_locks`). Reached through [`crate::uow::Tx::dav_locks`] (design D-4a.3,
//! decision C14 of D-4a.6).
//!
//! Locks live in the database so a lock taken through one node holds on every node. Expired
//! rows are never returned as covering a node; the `dav.lock_sweep` singleton deletes them.

use async_trait::async_trait;
use rustdrive_domain::{DavLock, LockToken, NodeId, TenantId, Timestamp};

use crate::error::AppError;

#[async_trait]
pub trait DavLockRepo: Send {
    async fn insert(&mut self, lock: &DavLock) -> Result<(), AppError>;

    /// The lock with `token`, expired or not.
    async fn get(
        &mut self,
        tenant: TenantId,
        token: &LockToken,
    ) -> Result<Option<DavLock>, AppError>;

    /// The locks unexpired at `at` that cover `node`: its own, and the depth-infinity locks of
    /// its ancestors. Write use cases decide with [`DavLock::blocks`].
    async fn covering(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        at: Timestamp,
    ) -> Result<Vec<DavLock>, AppError>;

    /// The locks unexpired at `at` on `node`'s descendants (not on `node` itself), whatever
    /// their depth: renaming, moving, trashing or deleting `node` changes or removes them, so
    /// one held by someone else makes those writes 423.
    async fn inside(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        at: Timestamp,
    ) -> Result<Vec<DavLock>, AppError>;

    /// Moves the lock's expiry to `expires_at`; returns whether the lock exists.
    async fn refresh(
        &mut self,
        tenant: TenantId,
        token: &LockToken,
        expires_at: Timestamp,
    ) -> Result<bool, AppError>;

    /// Returns whether a lock was deleted.
    async fn delete(&mut self, tenant: TenantId, token: &LockToken) -> Result<bool, AppError>;

    /// Deletes up to `limit` locks that expired before `before`, in every tenant (the sweep's
    /// work list); returns how many.
    async fn delete_expired(&mut self, before: Timestamp, limit: u32) -> Result<u64, AppError>;
}
