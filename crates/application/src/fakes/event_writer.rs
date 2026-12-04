use async_trait::async_trait;
use rustdrive_domain::{Event, EventSeq, NewEvent};

use super::FakeTx;
use crate::error::AppError;
use crate::ports::EventWriter;

#[derive(Debug, Clone, Default)]
pub struct EventTable {
    /// In sequence order.
    pub events: Vec<Event>,
    pub last_seq: i64,
}

#[async_trait]
impl EventWriter for FakeTx {
    async fn append(&mut self, event: &NewEvent) -> Result<EventSeq, AppError> {
        let at = self.now();
        let table = &mut self.state().events;
        table.last_seq += 1;
        let seq = EventSeq(table.last_seq);
        table.events.push(Event::stored(seq, at, event.clone()));
        Ok(seq)
    }
}
