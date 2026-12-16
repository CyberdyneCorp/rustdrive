//! The quarantine sweep: a singleton task (`virus_scan.sweep`) that deletes uploads still
//! quarantined `virus_scan.quarantine_max_age_hours` after they were created.
//!
//! A quarantined node whose `virus_scan` job was dead-lettered (unscannable content, or the
//! scanner unavailable for longer than the retry budget) is invisible to everyone, yet keeps
//! its blob, its storage and its name in the folder (an upload of the same name gets
//! `name_conflict`). Operators can requeue the job while the node is younger than the limit;
//! after it, the sweep deletes the node with its versions, releases its blob reference and
//! writes an audited `file.quarantine_expired`, never in the change feed.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{EventKind, NewEvent, NodeId, TenantId, Timestamp};

use super::remove_quarantined;
use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::Clock;
use crate::ports::singleton_lock::SingletonGuard;
use crate::retention::lock_deletions;
use crate::uow::UnitOfWork;

/// Deletes stale quarantined uploads, one per transaction, oldest first.
#[derive(Debug)]
pub struct QuarantineSweep {
    uow: Arc<dyn UnitOfWork>,
    clock: Arc<dyn Clock>,
    max_age: Duration,
    batch: u16,
}

impl QuarantineSweep {
    /// The singleton's lock name.
    pub const NAME: &'static str = "virus_scan.sweep";
    /// Pause between two passes.
    pub const INTERVAL: Duration = Duration::from_mins(15);
    /// Nodes read per batch.
    pub const BATCH: u16 = 100;

    pub fn new(uow: Arc<dyn UnitOfWork>, clock: Arc<dyn Clock>, max_age: Duration) -> Self {
        Self {
            uow,
            clock,
            max_age,
            batch: Self::BATCH,
        }
    }

    /// Reads `batch` nodes per round (tests use small batches).
    #[must_use]
    pub fn with_batch(mut self, batch: u16) -> Self {
        self.batch = batch.max(1);
        self
    }

    /// Deletes one stale node, unless its scan settled it meanwhile or the shard no longer
    /// holds its tenant `active` (phase 8, T5). Returns whether it deleted anything.
    async fn sweep_one(
        &self,
        tenant: TenantId,
        id: NodeId,
        cutoff: Timestamp,
    ) -> Result<bool, AppError> {
        let mut tx = self.uow.begin().await?;
        if !tx.gate_tenant(tenant, false).await? {
            return Ok(false);
        }
        let lock = lock_deletions(tx.as_mut(), tenant).await?;
        let node = tx.tree().get_quarantined_for_update(tenant, id).await?;
        let Some(node) = node.filter(|n| n.created_at < cutoff) else {
            return Ok(false);
        };
        let removed = remove_quarantined(tx.as_mut(), &lock, &node).await?;
        let parent = node.parent.map(|p| p.to_string());
        let event = NewEvent::new(tenant, EventKind::FileQuarantineExpired, None)
            .node(&node)
            .field("name", node.name.as_str())
            .field("parent", parent)
            .field("uploaded_by", node.created_by.as_str())
            .field("nodes", removed);
        tx.events().append(&event).await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn stale(&self, cutoff: Timestamp) -> Result<Vec<(TenantId, NodeId)>, AppError> {
        let mut tx = self.uow.begin().await?;
        tx.tree().quarantined_before(cutoff, self.batch).await
    }
}

#[async_trait]
impl SingletonTask for QuarantineSweep {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        Self::INTERVAL
    }

    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        let cutoff = self.clock.now() - self.max_age;
        loop {
            let batch = self.stale(cutoff).await?;
            let mut swept = 0;
            for (tenant, id) in &batch {
                if !guard.still_held().await {
                    return Ok(());
                }
                swept += usize::from(self.sweep_one(*tenant, *id, cutoff).await?);
            }
            // A short batch was the last; a batch of only skipped nodes cannot repeat forever.
            if batch.len() < usize::from(self.batch) || swept == 0 {
                return Ok(());
            }
        }
    }
}
