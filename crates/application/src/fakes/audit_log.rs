use std::sync::Mutex;

use async_trait::async_trait;
use rustdrive_domain::{Event, TenantId};

use super::paginate;
use crate::error::{AppError, ErrorCode};
use crate::ports::AuditLog;
use crate::ports::audit_log::{AuditEntry, ChainHead, Checkpoint, PendingEvent, UnsignedHead};
use crate::ports::page::{Page, PageRequest};

/// Chain entries and checkpoints in memory. `pending` is fed by the test with
/// [`FakeAuditLog::push_event`] (the real adapter reads the events table).
#[derive(Debug, Default)]
pub struct FakeAuditLog {
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    events: Vec<Event>,
    entries: Vec<AuditEntry>,
    checkpoints: Vec<Checkpoint>,
    /// Tenants whose checkpoints the log refuses, with the error code (a fenced tenant's shard).
    refused: Vec<(TenantId, ErrorCode)>,
}

impl FakeAuditLog {
    pub fn push_event(&self, event: Event) {
        self.lock().events.push(event);
    }

    pub fn entries(&self) -> Vec<AuditEntry> {
        self.lock().entries.clone()
    }

    /// `add_checkpoint` for `tenant` fails with `code` from now on (as a shard refuses a fenced
    /// tenant's checkpoint).
    pub fn refuse_checkpoints(&self, tenant: TenantId, code: ErrorCode) {
        self.lock().refused.push((tenant, code));
    }

    pub fn all_checkpoints(&self) -> Vec<Checkpoint> {
        self.lock().checkpoints.clone()
    }

    /// Replaces the stored entry with the same tenant and sequence, as an attacker with
    /// database access would.
    pub fn tamper(&self, entry: AuditEntry) {
        let mut inner = self.lock();
        if let Some(stored) = inner
            .entries
            .iter_mut()
            .find(|e| e.tenant == entry.tenant && e.seq == entry.seq)
        {
            *stored = entry;
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[async_trait]
impl AuditLog for FakeAuditLog {
    async fn pending_events(&self, limit: u16) -> Result<Vec<PendingEvent>, AppError> {
        let inner = self.lock();
        let chained = |e: &Event| inner.entries.iter().any(|c| c.event_seq == e.seq);
        let mut pending: Vec<_> = inner
            .events
            .iter()
            .filter(|e| e.audited && !chained(e))
            .map(PendingEvent::from)
            .collect();
        pending.sort_by_key(|e| e.seq);
        pending.truncate(usize::from(limit));
        Ok(pending)
    }

    async fn head(&self, tenant: TenantId) -> Result<Option<ChainHead>, AppError> {
        Ok(self
            .lock()
            .entries
            .iter()
            .rfind(|e| e.tenant == tenant)
            .map(|e| ChainHead {
                seq: e.seq,
                hash: e.entry_hash.clone(),
            }))
    }

    async fn append(&self, entries: &[AuditEntry]) -> Result<(), AppError> {
        let mut inner = self.lock();
        let before = inner.entries.len();
        for entry in entries {
            let head = inner.entries.iter().rfind(|e| e.tenant == entry.tenant);
            let expected = head.map_or(1, |h| h.seq + 1);
            let duplicate = inner.entries.iter().any(|e| e.event_seq == entry.event_seq);
            if entry.seq != expected || duplicate {
                // All or nothing, like the database transaction.
                inner.entries.truncate(before);
                return Err(AppError::conflict("audit sequence gap or duplicate event"));
            }
            inner.entries.push(entry.clone());
        }
        Ok(())
    }

    async fn entries(
        &self,
        tenant: TenantId,
        from: i64,
        page: &PageRequest,
    ) -> Result<Page<AuditEntry>, AppError> {
        let mine: Vec<_> = self
            .lock()
            .entries
            .iter()
            .filter(|e| e.tenant == tenant && e.seq >= from)
            .cloned()
            .collect();
        Ok(paginate(mine, page))
    }

    async fn add_checkpoint(&self, checkpoint: &Checkpoint) -> Result<(), AppError> {
        let mut inner = self.lock();
        let refused = inner
            .refused
            .iter()
            .rev()
            .find(|(t, _)| *t == checkpoint.tenant);
        if let Some((_, code)) = refused {
            return Err(AppError::new(*code, "the checkpoint is refused"));
        }
        inner.checkpoints.push(checkpoint.clone());
        Ok(())
    }

    async fn unsigned_heads(&self) -> Result<Vec<UnsignedHead>, AppError> {
        let inner = self.lock();
        let mut tenants: Vec<TenantId> = inner.entries.iter().map(|e| e.tenant).collect();
        tenants.sort_unstable();
        tenants.dedup();
        let unsigned = |tenant: TenantId| {
            let signed_seq = inner
                .checkpoints
                .iter()
                .filter(|c| c.tenant == tenant)
                .map(|c| c.seq)
                .max()
                .unwrap_or(0);
            let mut newer = inner
                .entries
                .iter()
                .filter(move |e| e.tenant == tenant && e.seq > signed_seq);
            let oldest = newer.next()?;
            let head = newer.next_back().unwrap_or(oldest);
            Some(UnsignedHead {
                tenant,
                head: ChainHead {
                    seq: head.seq,
                    hash: head.entry_hash.clone(),
                },
                signed_seq,
                oldest_unsigned_at: oldest.at,
            })
        };
        Ok(tenants.into_iter().filter_map(unsigned).collect())
    }

    async fn checkpoints(&self, tenant: TenantId, from: i64) -> Result<Vec<Checkpoint>, AppError> {
        Ok(self
            .lock()
            .checkpoints
            .iter()
            .filter(|c| c.tenant == tenant && c.seq >= from)
            .cloned()
            .collect())
    }
}
