//! The event bus (decision B4): Postgres `LISTEN/NOTIFY` wake-ups after committed events.

use std::sync::Arc;

use rustdrive_application::ports::EventBus;
use rustdrive_postgres::{Database, PgEventBus};

/// A bus on the shared pool. Publishing needs no setup; the listener connection opens on the
/// first subscription.
pub fn event_bus(db: &Database) -> Arc<dyn EventBus> {
    Arc::new(PgEventBus::new(db))
}
