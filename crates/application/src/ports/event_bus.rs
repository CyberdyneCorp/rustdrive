//! Cross-node wake-ups for committed events (decision B4).
//!
//! After a transaction that appended events commits, the writer publishes the highest `seq`
//! it wrote. Every subscriber on every node is woken with it and re-reads events after its
//! last seen `seq` through `EventReader`; a wake-up never carries the event itself, so a lost
//! or duplicated wake-up costs a re-read, not correctness. The decision cache drops entries on
//! `permission.*`, `file.moved` and `node.*` events this way (decision B7), and phase 5 (SSE,
//! webhooks) reuses the bus.
//!
//! Adapters: Postgres `LISTEN/NOTIFY` (`crates/adapters/postgres/src/event_bus.rs`) and an
//! in-process broadcast in `crate::fakes`.

use std::fmt;
use std::pin::Pin;

use async_trait::async_trait;
use futures_core::Stream;
use rustdrive_domain::EventSeq;

use crate::error::AppError;

/// What a subscriber is woken with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Wake {
    /// Events up to this `seq` are committed.
    Committed(EventSeq),
    /// Wake-ups may have been missed (a reconnect, a slow subscriber): re-read from the last
    /// seen `seq`.
    Resync,
}

/// A subscription: an endless stream of wake-ups, ending only when the bus shuts down.
pub type Wakeups = Pin<Box<dyn Stream<Item = Wake> + Send>>;

#[async_trait]
pub trait EventBus: Send + Sync + fmt::Debug {
    /// Wakes every subscriber on every node. Call it after the commit, never inside a
    /// transaction. A failure loses only the wake-up: subscribers catch up on their next one.
    async fn publish(&self, seq: EventSeq) -> Result<(), AppError>;

    /// Starts receiving wake-ups published from now on (on this node and others).
    async fn subscribe(&self) -> Result<Wakeups, AppError>;
}
