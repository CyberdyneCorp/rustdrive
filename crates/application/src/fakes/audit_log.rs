use std::sync::Mutex;

use async_trait::async_trait;
use rustdrive_domain::{Event, EventSeq, TenantId};

use super::paginate;
use crate::error::AppError;
use crate::ports::AuditLog;
use crate::ports::audit_log::{AuditEntry, ChainHead, Checkpoint};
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
}

impl FakeAuditLog {
    pub fn push_event(&self, event: Event) {
        self.lock().events.push(event);
    }

    pub fn entries(&self) -> Vec<AuditEntry> {
        self.lock().entries.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[async_trait]
impl AuditLog for FakeAuditLog {
    async fn last_event_seq(&self) -> Result<Option<EventSeq>, AppError> {
        Ok(self.lock().entries.iter().map(|e| e.event_seq).max())
    }

    async fn pending_events(&self, after: EventSeq, limit: u16) -> Result<Vec<Event>, AppError> {
        Ok(self
            .lock()
            .events
            .iter()
            .filter(|e| e.audited && e.seq > after)
            .take(usize::from(limit))
            .cloned()
            .collect())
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
        for entry in entries {
            let head = inner.entries.iter().rfind(|e| e.tenant == entry.tenant);
            let expected = head.map_or(1, |h| h.seq + 1);
            if entry.seq != expected {
                return Err(AppError::conflict("audit sequence gap"));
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
        self.lock().checkpoints.push(checkpoint.clone());
        Ok(())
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
