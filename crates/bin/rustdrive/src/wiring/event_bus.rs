//! The event bus (decision B4): Postgres `LISTEN/NOTIFY` wake-ups after committed events.
//!
//! One bus per process and database (phase 5, task 1.1): the unit of work, the decision cache,
//! the credential revocation follower and the change stream's `WatchHub` share it, so a node
//! holds a single listener connection however many callers subscribe. Each shard is a database
//! of its own, so a node serving several shards holds one bus per shard and a shard's events
//! wake only its own subscribers (phase 8, T12).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use rustdrive_application::ports::EventBus;
use rustdrive_postgres::{Database, PgEventBus};

/// Which database a pool connects to: `NOTIFY` reaches the listeners of one database.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct DatabaseKey {
    host: String,
    port: u16,
    socket: Option<PathBuf>,
    database: Option<String>,
    username: String,
}

impl DatabaseKey {
    fn of(db: &Database) -> Self {
        let options = db.pool().connect_options();
        Self {
            host: options.get_host().to_owned(),
            port: options.get_port(),
            socket: options.get_socket().cloned(),
            database: options.get_database().map(str::to_owned),
            username: options.get_username().to_owned(),
        }
    }
}

/// The live buses of this process. Entries are weak: a bus nobody holds any more closes its
/// listener, and the next caller opens a new one.
fn buses() -> &'static Mutex<HashMap<DatabaseKey, Weak<PgEventBus>>> {
    static BUSES: OnceLock<Mutex<HashMap<DatabaseKey, Weak<PgEventBus>>>> = OnceLock::new();
    BUSES.get_or_init(Mutex::default)
}

/// The process's bus for `db`. Publishing needs no setup; the listener connection opens on the
/// first subscription and is shared by every later one.
pub fn event_bus(db: &Database) -> Arc<dyn EventBus> {
    let key = DatabaseKey::of(db);
    let mut buses = buses().lock().unwrap_or_else(PoisonError::into_inner);
    buses.retain(|_, bus| bus.strong_count() > 0);
    if let Some(bus) = buses.get(&key).and_then(Weak::upgrade) {
        return bus;
    }
    let bus = Arc::new(PgEventBus::new(db));
    buses.insert(key, Arc::downgrade(&bus));
    bus
}

#[cfg(test)]
mod tests {
    use rustdrive_postgres::DbSettings;

    use super::*;

    fn lazy(url: &str) -> Database {
        Database::connect_lazy(&DbSettings {
            url: url.to_owned(),
            max_connections: 2,
        })
        .unwrap()
    }

    #[tokio::test]
    async fn every_caller_on_one_database_shares_one_bus() {
        let url = "postgres://bus@127.0.0.1:1/shared_bus_test";
        let first = event_bus(&lazy(url));
        let again = event_bus(&lazy(url));
        assert!(
            Arc::ptr_eq(&first, &again),
            "one bus, one listener connection"
        );

        let other = event_bus(&lazy("postgres://bus@127.0.0.1:1/another_bus_test"));
        assert!(!Arc::ptr_eq(&first, &other), "a bus per database");
    }

    #[tokio::test]
    async fn a_bus_nobody_holds_is_replaced() {
        let url = "postgres://bus@127.0.0.1:1/dropped_bus_test";
        drop(event_bus(&lazy(url)));
        let key = DatabaseKey::of(&lazy(url));
        // Another test's call may already have pruned the dead entry.
        let entry = buses().lock().unwrap().get(&key).and_then(Weak::upgrade);
        assert!(entry.is_none(), "the registry does not keep a bus alive");

        let second = event_bus(&lazy(url));
        let entry = buses().lock().unwrap().get(&key).and_then(Weak::upgrade);
        assert!(entry.is_some_and(|bus| Arc::ptr_eq(&(bus as Arc<dyn EventBus>), &second)));
    }
}
