//! The singleton audit writer (decision A3).
//!
//! Commit transactions only flag events `audited`. One writer in the cluster, elected through
//! [`SingletonLock`], turns those events into chain entries and signs checkpoints. Each
//! [`AuditWriter::tick`] drains what is pending; the process calls it on an interval.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;

use rustdrive_domain::TenantId;

use crate::audit::chain::next_entry;
use crate::audit::checkpoint::{CheckpointPolicy, sign_due_heads};
use crate::error::AppError;
use crate::ports::audit_log::{AuditEntry, ChainHead, PendingEvent};
use crate::ports::kms::KmsKeyId;
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::{AuditLog, Clock, Kms, SingletonLock};

/// Name of the singleton lock the writer holds while it works.
pub const WRITER_LOCK: &str = "audit.writer";

/// Events appended per round trip unless configured otherwise.
pub const DEFAULT_BATCH: u16 = 500;

/// Settings of the writer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriterSettings {
    /// Events read and appended per database round trip.
    pub batch: u16,
    pub checkpoints: CheckpointPolicy,
    /// The Ed25519 KMS key that signs checkpoints.
    pub signing_key: KmsKeyId,
}

/// What one tick did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TickReport {
    /// `false` when another node holds the writer lock; nothing was done.
    pub leader: bool,
    pub appended: usize,
    pub checkpoints: usize,
}

/// The chain writer and checkpoint signer.
#[derive(Debug, Clone)]
pub struct AuditWriter {
    log: Arc<dyn AuditLog>,
    lock: Arc<dyn SingletonLock>,
    kms: Arc<dyn Kms>,
    clock: Arc<dyn Clock>,
    settings: WriterSettings,
}

impl AuditWriter {
    pub fn new(
        log: Arc<dyn AuditLog>,
        lock: Arc<dyn SingletonLock>,
        kms: Arc<dyn Kms>,
        clock: Arc<dyn Clock>,
        settings: WriterSettings,
    ) -> Self {
        Self {
            log,
            lock,
            kms,
            clock,
            settings,
        }
    }

    /// Appends every pending audited event and signs the heads that are due, if this node
    /// wins the writer lock.
    pub async fn tick(&self) -> Result<TickReport, AppError> {
        let Some(mut guard) = self.lock.try_acquire(WRITER_LOCK).await? else {
            return Ok(TickReport::default());
        };
        let result = self.work(guard.as_mut()).await;
        guard.release().await?;
        result
    }

    /// [`Self::tick`] on a node that already holds the writer lock through `guard`, which it
    /// keeps: the worker runs the writer as a [`SingletonTask`](crate::jobs::SingletonTask),
    /// so exactly one node reports holding `audit.writer` (phase 7, S2).
    pub async fn tick_held(&self, guard: &mut dyn SingletonGuard) -> Result<TickReport, AppError> {
        self.work(guard).await
    }

    /// Batch by batch while the lock is held, signing the heads that are due after each
    /// batch. A tenant's unsigned tail therefore never exceeds `every_entries + batch` entries,
    /// the bound verification enforces ([`VerifyPolicy`](crate::audit::VerifyPolicy)).
    async fn work(&self, guard: &mut dyn SingletonGuard) -> Result<TickReport, AppError> {
        let mut report = TickReport {
            leader: true,
            ..TickReport::default()
        };
        while guard.still_held().await {
            let appended = self.append_batch().await?;
            report.appended += appended;
            report.checkpoints += self.sign_due().await?;
            if appended < usize::from(self.batch()) {
                break;
            }
        }
        Ok(report)
    }

    /// Chains the next batch of pending events. An event whose transaction commits late (with
    /// a lower sequence number) is still pending afterwards, so it is picked up next time.
    async fn append_batch(&self) -> Result<usize, AppError> {
        let events = self.log.pending_events(self.batch()).await?;
        if events.is_empty() {
            return Ok(0);
        }
        let entries = self.chain(&events).await?;
        self.log.append(&entries).await?;
        Ok(entries.len())
    }

    fn batch(&self) -> u16 {
        self.settings.batch.max(1)
    }

    async fn sign_due(&self) -> Result<usize, AppError> {
        let s = &self.settings;
        let now = self.clock.now();
        sign_due_heads(&*self.log, &*self.kms, &s.signing_key, s.checkpoints, now).await
    }

    /// Chain entries for `events`, continuing each tenant's current head.
    async fn chain(&self, events: &[PendingEvent]) -> Result<Vec<AuditEntry>, AppError> {
        let mut heads: HashMap<TenantId, Option<ChainHead>> = HashMap::new();
        let mut entries = Vec::with_capacity(events.len());
        for event in events {
            let head = match heads.entry(event.tenant) {
                Entry::Occupied(known) => known.into_mut(),
                Entry::Vacant(slot) => slot.insert(self.log.head(event.tenant).await?),
            };
            let entry = next_entry(head.as_ref(), event)?;
            *head = Some(ChainHead {
                seq: entry.seq,
                hash: entry.entry_hash.clone(),
            });
            entries.push(entry);
        }
        Ok(entries)
    }
}
