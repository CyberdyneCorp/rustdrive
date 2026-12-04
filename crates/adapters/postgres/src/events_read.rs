//! `EventReader` (stub; owned by W3-FEED).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::EventReader;
use rustdrive_application::ports::event_reader::EventQuery;
use rustdrive_domain::{Event, EventSeq, TenantId, Timestamp};

use crate::error::pending;
use crate::tx::PgTx;

#[async_trait]
impl EventReader for PgTx {
    async fn safe_watermark(&mut self) -> Result<EventSeq, AppError> {
        Err(pending("EventReader::safe_watermark"))
    }

    async fn read(&mut self, _query: &EventQuery) -> Result<Vec<Event>, AppError> {
        Err(pending("EventReader::read"))
    }

    async fn oldest(&mut self, _tenant: TenantId) -> Result<Option<EventSeq>, AppError> {
        Err(pending("EventReader::oldest"))
    }

    async fn purge_before(&mut self, _before: Timestamp, _limit: u32) -> Result<u64, AppError> {
        Err(pending("EventReader::purge_before"))
    }
}
