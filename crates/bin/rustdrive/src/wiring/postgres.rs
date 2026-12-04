//! The database pool and the transactional repositories.

use std::sync::Arc;

use anyhow::anyhow;
use rustdrive_application::UnitOfWork;
use rustdrive_postgres::{Database, DbSettings, PgUnitOfWork};

use crate::config::Config;

pub fn database(config: &Config) -> anyhow::Result<Database> {
    let url = config
        .database_url()
        .ok_or_else(|| anyhow!("database.url is not set"))?;
    Ok(Database::connect_lazy(&DbSettings {
        url: url.to_owned(),
        max_connections: config.database.max_connections,
    })?)
}

/// Transactions that wake event-bus subscribers after committing events.
pub fn unit_of_work(db: &Database) -> Arc<dyn UnitOfWork> {
    Arc::new(PgUnitOfWork::new(db).with_bus(super::event_bus::event_bus(db)))
}
