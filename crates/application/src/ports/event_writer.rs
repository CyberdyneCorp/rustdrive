//! Appends events in the caller's transaction (D9). Reached through [`crate::uow::Tx::events`].
//!
//! If the transaction rolls back, the event never existed.

use async_trait::async_trait;
use rustdrive_domain::{EventSeq, NewEvent};

use crate::error::AppError;

#[async_trait]
pub trait EventWriter: Send {
    /// Writes one event and returns its sequence number. The time is the database's.
    async fn append(&mut self, event: &NewEvent) -> Result<EventSeq, AppError>;
}
