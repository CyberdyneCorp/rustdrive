use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{Event, EventKind, EventSeq, NodeId, TenantId, Timestamp};

use super::FakeTx;
use crate::error::AppError;
use crate::ports::EventReader;
use crate::ports::event_reader::EventQuery;

/// Fake transactions are serialized, so every stored event is committed: the watermark is the
/// last sequence.
#[async_trait]
impl EventReader for FakeTx {
    async fn safe_watermark(&mut self) -> Result<EventSeq, AppError> {
        Ok(EventSeq(self.state().events.last_seq))
    }

    async fn safe_watermark_within(&mut self, _: Duration) -> Result<EventSeq, AppError> {
        self.safe_watermark().await
    }

    async fn read(&mut self, query: &EventQuery) -> Result<Vec<Event>, AppError> {
        let events = &self.state().events.events;
        Ok(events
            .iter()
            .filter(|e| query.matches(e))
            .take(usize::from(query.limit))
            .cloned()
            .collect())
    }

    async fn tenants_with_kinds(
        &mut self,
        after: EventSeq,
        up_to: EventSeq,
        kinds: &[EventKind],
    ) -> Result<Vec<TenantId>, AppError> {
        let events = &self.state().events.events;
        let mut tenants: Vec<TenantId> = events
            .iter()
            .filter(|e| e.seq > after && e.seq <= up_to && kinds.contains(&e.kind))
            .map(|e| e.tenant)
            .collect();
        tenants.sort_unstable();
        tenants.dedup();
        Ok(tenants)
    }

    async fn recent_for_node(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        kinds: &[EventKind],
        since: Timestamp,
    ) -> Result<Vec<Event>, AppError> {
        let events = &self.state().events.events;
        Ok(events
            .iter()
            .filter(|e| e.tenant == tenant && e.node == Some(node))
            .filter(|e| kinds.contains(&e.kind) && e.at >= since)
            .cloned()
            .collect())
    }

    async fn oldest(&mut self, tenant: TenantId) -> Result<Option<EventSeq>, AppError> {
        let events = &self.state().events.events;
        Ok(events.iter().find(|e| e.tenant == tenant).map(|e| e.seq))
    }

    async fn purge_before(&mut self, before: Timestamp, limit: u32) -> Result<u64, AppError> {
        let events = &mut self.state().events.events;
        let doomed = events
            .iter()
            .filter(|e| e.at < before)
            .take(limit as usize)
            .count();
        let mut left = doomed;
        events.retain(|e| {
            let drop = left > 0 && e.at < before;
            if drop {
                left -= 1;
            }
            !drop
        });
        Ok(doomed as u64)
    }
}
