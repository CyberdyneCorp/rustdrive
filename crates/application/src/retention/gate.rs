//! The deletion gate (R5): what every path that deletes content for good, or makes it
//! unreadable, asks in its own transaction before it changes anything.
//!
//! ```ignore
//! let mut tx = uow.begin().await?;
//! let lock = retention::lock_deletions(tx.as_mut(), tenant).await?;   // before any other lock
//! let node = /* lock and read what is to be deleted */;
//! lock.ensure_deletable(tx.as_mut(), DeletionScope::Subtree(node.id), Deletion::Requested).await?;
//! ```
//!
//! # Lock order
//!
//! Every transaction takes its locks in this order, and skips those it does not need:
//!
//! 1. the tenant gate (`tenant_residency`, shared), where the transaction begins;
//! 2. **the tenant's `tenant_retention` row**: shared by deletions, shreds and moves
//!    ([`lock_deletions`]), exclusive by changes of holds;
//! 3. nodes, in the order the use case documents;
//! 4. the usage counters, then blobs and keys ([`crate::content::accounting`]);
//! 5. events and outbox entries, last.
//!
//! A change of a hold takes 1, 2 and 5 only, so it waits for deletions in flight and never holds
//! what one of them waits for. The database's triggers (migration 1401) take the shared lock
//! again for each row, which a transaction that already has it gets at once.
//!
//! The lock and the check are two statements on purpose: a statement's snapshot is taken before
//! it waits for a lock, so a check in the same statement would not see the hold it waited for.
//! [`DeletionLock`] is the only way to the check, so the order cannot be turned around.

use rustdrive_domain::{Deletion, EventKind, NewEvent, SubjectId, TenantId};

use super::metrics::record_refusal;
use crate::error::{AppError, ErrorCode};
use crate::ports::{DeletionScope, TenantRetention};
use crate::uow::{Tx, UnitOfWork};

/// Proof that the transaction holds the tenant's deletion lock, shared.
#[derive(Debug)]
#[must_use = "ask `ensure_deletable` before deleting, or say why the path need not"]
pub struct DeletionLock {
    tenant: TenantId,
    row: TenantRetention,
}

/// Takes the tenant's deletion lock, shared, until `tx` ends. Call it before the transaction
/// locks any node (see the module documentation).
pub async fn lock_deletions(tx: &mut dyn Tx, tenant: TenantId) -> Result<DeletionLock, AppError> {
    let row = tx.retention().lock_shared(tenant).await?;
    Ok(DeletionLock { tenant, row })
}

impl DeletionLock {
    /// Fails with `retained` when a hold or a minimum retention keeps anything in `scope`.
    /// Nothing was changed then; the caller drops the transaction and records the refusal
    /// ([`recorded`]).
    pub async fn ensure_deletable(
        &self,
        tx: &mut dyn Tx,
        scope: DeletionScope<'_>,
        deletion: Deletion,
    ) -> Result<(), AppError> {
        if self.is_preserved(tx, scope, deletion).await? {
            return Err(AppError::retained());
        }
        Ok(())
    }

    /// Whether anything in `scope` is kept from `deletion`. A tenant that uses neither holds nor
    /// retention is not asked further, except for an automatic deletion: a hold lifted less than
    /// 7 days ago still counts for it.
    pub async fn is_preserved(
        &self,
        tx: &mut dyn Tx,
        scope: DeletionScope<'_>,
        deletion: Deletion,
    ) -> Result<bool, AppError> {
        if deletion == Deletion::Requested && !self.row.in_use() {
            return Ok(false);
        }
        let retention = tx.retention();
        retention.is_preserved(self.tenant, scope, deletion).await
    }
}

/// The operation a refusal stopped: the `operation` of its `retention.refused` event and the
/// `path` of the metric, so the names are stable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RefusedOperation {
    /// Permanent delete of a node (P5).
    DeleteNode,
    /// Emptying the trash, which kept some items (P6).
    EmptyTrash,
    /// The trash purge, meeting an item held since it was listed (P7, P8).
    PurgeTrash,
    /// Delete of a version (P9).
    DeleteVersion,
    /// Version pruning, meeting a file held since it was listed (P10).
    PruneVersions,
    /// The compensation of a creation whose relationship could not be written (P13).
    UndoCreation,
    /// Crypto-shredding of one blob (P15).
    ShredBlob,
    /// Crypto-shredding of the tenant's keys (P16).
    ShredTenant,
}

impl RefusedOperation {
    pub const ALL: [RefusedOperation; 8] = [
        RefusedOperation::DeleteNode,
        RefusedOperation::EmptyTrash,
        RefusedOperation::DeleteVersion,
        RefusedOperation::UndoCreation,
        RefusedOperation::ShredBlob,
        RefusedOperation::ShredTenant,
        RefusedOperation::PurgeTrash,
        RefusedOperation::PruneVersions,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            RefusedOperation::DeleteNode => "node.delete",
            RefusedOperation::EmptyTrash => "trash.empty",
            RefusedOperation::PurgeTrash => "trash.purge",
            RefusedOperation::DeleteVersion => "version.delete",
            RefusedOperation::PruneVersions => "versions.prune",
            RefusedOperation::UndoCreation => "creation.undo",
            RefusedOperation::ShredBlob => "keys.shred_blob",
            RefusedOperation::ShredTenant => "keys.shred_tenant",
        }
    }
}

/// A refused deletion, for the audit log (R6, R9): who asked for what. The event is hidden from
/// the feed and webhooks and names no hold.
#[derive(Debug, Clone, PartialEq)]
pub struct Refusal {
    operation: RefusedOperation,
    event: NewEvent,
}

impl Refusal {
    /// `actor` is `None` for background work.
    pub fn new(tenant: TenantId, actor: Option<&SubjectId>, operation: RefusedOperation) -> Self {
        let event = NewEvent::new(tenant, EventKind::RetentionRefused, actor.cloned())
            .field("operation", operation.as_str());
        Self { operation, event }
    }

    /// Adds what the operation was on to the event.
    #[must_use]
    pub fn on(mut self, describe: impl FnOnce(NewEvent) -> NewEvent) -> Self {
        self.event = describe(self.event);
        self
    }

    /// Records the refusal in `tx`, which goes on, and counts it.
    pub async fn append(&self, tx: &mut dyn Tx) -> Result<(), AppError> {
        tx.events().append(&self.event).await?;
        record_refusal(self.operation);
        Ok(())
    }

    /// Records the refusal in a transaction of its own: the refused one is rolled back.
    pub async fn record(&self, uow: &dyn UnitOfWork) -> Result<(), AppError> {
        let mut tx = uow.begin().await?;
        self.append(tx.as_mut()).await?;
        tx.commit().await
    }
}

/// `result`, recording `refusal` first when it is `retained`, whether the gate or a trigger said
/// so. The refused transaction must be over. If the refusal cannot be recorded, its error is
/// returned instead, as for a denied access.
pub async fn recorded<T>(
    uow: &dyn UnitOfWork,
    refusal: Refusal,
    result: Result<T, AppError>,
) -> Result<T, AppError> {
    if let Err(err) = &result
        && err.code() == ErrorCode::Retained
    {
        refusal.record(uow).await?;
    }
    result
}
