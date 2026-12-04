//! Appends events in the caller's transaction (D9). Reached through [`crate::uow::Tx::events`].
//!
//! If the transaction rolls back, the event never existed.
//!
//! **Append last.** From its first append until it ends, a transaction holds back the change
//! feed's safe watermark for every tenant (`EventReader::safe_watermark`; the feed answers 503
//! after 2 s). Append events as the last step before commit, after any slow work (KMS, blob
//! store, other network calls).

use async_trait::async_trait;
use rustdrive_domain::{EventSeq, NewEvent};

use crate::error::AppError;

#[async_trait]
pub trait EventWriter: Send {
    /// Writes one event and returns its sequence number. The time is the database's.
    async fn append(&mut self, event: &NewEvent) -> Result<EventSeq, AppError>;
}
