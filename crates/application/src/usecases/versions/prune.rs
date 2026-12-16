//! Version pruning: a singleton task (`versions.prune`) that deletes old versions the retention
//! policies no longer keep (retention R4).
//!
//! A version goes when every version rule its file follows says so: it is not among the newest
//! `version_keep_last`, and it stopped being current (the next version was created) more than
//! `version_keep_days` ago. The current version, a keep-forever one, a preserved one and those of
//! a trashed or quarantined file stay. A label does not protect a version.
//!
//! The pass walks the files with several versions of each tenant with a version rule, so without
//! one it reads a single, usually empty, list. Each file is judged again in the transaction that
//! deletes from it, behind the tenant gate and the deletion lock, at most [`VersionPrune::BATCH`]
//! versions at a time. Every deleted version releases its blob and its bytes, and writes an
//! audited `version.deleted` with `reason: version_retention`. Nothing is deleted while automatic
//! deletion is stopped ([`AutomaticDeletion`]).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{
    EventKind, LevelPolicy, NewEvent, Node, NodeId, TenantId, Timestamp, Version,
};

use crate::content::release_versions;
use crate::error::{AppError, ErrorCode};
use crate::jobs::SingletonTask;
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::tree_repo::DeletedVersion;
use crate::ports::{Clock, PrunableFiles};
use crate::quota::Meter;
use crate::retention::metrics::record_pruned;
use crate::retention::{self, AutomaticDeletion, Refusal, RefusedOperation, lock_deletions};
use crate::uow::{Tx, UnitOfWork};

/// Deletes the versions past their policy.
#[derive(Debug)]
pub struct VersionPrune {
    uow: Arc<dyn UnitOfWork>,
    clock: Arc<dyn Clock>,
    /// `retention.prune_interval_seconds`.
    interval: Duration,
    batch: u16,
    /// The quota level policy: released bytes may clear a level (Q13).
    levels: LevelPolicy,
    automatic: Option<Arc<AutomaticDeletion>>,
}

impl VersionPrune {
    /// The singleton's lock name.
    pub const NAME: &'static str = "versions.prune";
    /// Files looked at per page, and versions deleted per transaction.
    pub const BATCH: u16 = 500;
    /// The `reason` of its `version.deleted` events.
    pub const REASON: &'static str = "version_retention";

    pub fn new(uow: Arc<dyn UnitOfWork>, clock: Arc<dyn Clock>, interval: Duration) -> Self {
        Self {
            uow,
            clock,
            interval,
            batch: Self::BATCH,
            levels: LevelPolicy::default(),
            automatic: None,
        }
    }

    /// Deletes nothing while `automatic` is stopped. Every worker sets it.
    #[must_use]
    pub fn with_automatic(mut self, automatic: Arc<AutomaticDeletion>) -> Self {
        self.automatic = Some(automatic);
        self
    }

    /// Writes level events with `levels` (`quotas.warning_levels`, `quotas.hysteresis_percent`).
    #[must_use]
    pub fn with_levels(mut self, levels: LevelPolicy) -> Self {
        self.levels = levels;
        self
    }

    /// Uses pages and transactions of `batch` (tests use small ones).
    #[must_use]
    pub fn with_batch(mut self, batch: u16) -> Self {
        self.batch = batch.max(1);
        self
    }

    /// Walks the tenant's files; `false` when the pass must stop.
    async fn prune_tenant(
        &self,
        tenant: TenantId,
        at: Timestamp,
        guard: &mut dyn SingletonGuard,
    ) -> Result<bool, AppError> {
        let mut after = None;
        loop {
            if !retention::allows(self.automatic.as_ref(), Self::NAME).await? {
                return Ok(false);
            }
            let PrunableFiles { due, next } = {
                let mut tx = self.uow.begin().await?;
                let files = tx.retention_due();
                files.prunable_files(tenant, at, after, self.batch).await?
            };
            for file in due {
                if !self.prune_file(tenant, file, at, guard).await? {
                    return Ok(false);
                }
            }
            after = next;
            if after.is_none() {
                return Ok(true);
            }
        }
    }

    /// Deletes the due versions of `file`; `false` when the pass must stop, because the lock is
    /// lost. A hold the database saw and the check did not keeps the file's versions, and the
    /// pass goes on.
    async fn prune_file(
        &self,
        tenant: TenantId,
        file: NodeId,
        at: Timestamp,
        guard: &mut dyn SingletonGuard,
    ) -> Result<bool, AppError> {
        loop {
            if !guard.still_held().await {
                return Ok(false);
            }
            match self.prune_batch(tenant, file, at).await {
                Ok(deleted) if deleted < usize::from(self.batch) => return Ok(true),
                Ok(_) => {}
                Err(err) if err.code() == ErrorCode::Retained => {
                    Refusal::new(tenant, None, RefusedOperation::PruneVersions)
                        .on(|e| e.node_id(file))
                        .record(self.uow.as_ref())
                        .await?;
                    tracing::info!(%tenant, node = %file, "versions.prune skipped a preserved file");
                    return Ok(true);
                }
                Err(err) => return Err(err),
            }
        }
    }

    /// Deletes up to one batch of `file`'s due versions in one transaction, and returns how
    /// many. None when the shard does not hold the tenant `active` (phase 8, T5).
    pub(super) async fn prune_batch(
        &self,
        tenant: TenantId,
        file: NodeId,
        at: Timestamp,
    ) -> Result<usize, AppError> {
        let mut tx = self.uow.begin().await?;
        if !tx.gate_tenant(tenant, false).await? {
            return Ok(0);
        }
        // `due_versions` leaves out what is kept, so the lock is all this asks of the gate.
        let _lock = lock_deletions(tx.as_mut(), tenant).await?;
        let Some(node) = tx.tree().get_for_update(tenant, file).await? else {
            return Ok(0);
        };
        let due = tx.retention_due();
        let due = due.due_versions(tenant, file, at, self.batch).await?;
        if due.is_empty() {
            return Ok(0);
        }
        let meter = Meter::new(&self.levels, None, self.clock.now());
        delete(tx.as_mut(), meter, &node, &due).await?;
        tx.commit().await?;
        record_pruned(due.len());
        Ok(due.len())
    }
}

/// Deletes `versions` of `node`, releases them and records each.
async fn delete(
    tx: &mut dyn Tx,
    meter: Meter<'_>,
    node: &Node,
    versions: &[Version],
) -> Result<(), AppError> {
    let mut released = Vec::with_capacity(versions.len());
    for version in versions {
        tx.versions().delete(node.tenant, version.id).await?;
        released.push(DeletedVersion {
            blob: version.blob,
            size: version.size,
            created_by: version.created_by.clone(),
        });
    }
    release_versions(tx, meter, node.tenant, &released).await?;
    for version in versions {
        let event = NewEvent::new(node.tenant, EventKind::VersionDeleted, None)
            .node(node)
            .field("version", version.id.to_string())
            .field("number", version.number)
            .field("blob", version.blob.to_string())
            .field("reason", VersionPrune::REASON);
        tx.events().append(&event).await?;
    }
    Ok(())
}

#[async_trait]
impl SingletonTask for VersionPrune {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        self.interval
    }

    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        let at = self.clock.now();
        let tenants = {
            let mut tx = self.uow.begin().await?;
            tx.retention_due().tenants_with_version_rules(at).await?
        };
        for tenant in tenants {
            if !self.prune_tenant(tenant, at, guard).await? {
                break;
            }
        }
        Ok(())
    }
}
