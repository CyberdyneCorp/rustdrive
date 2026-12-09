//! The database pool and the transactional repositories.

use std::sync::Arc;

use anyhow::anyhow;
use rustdrive_application::UnitOfWork;
use rustdrive_application::ports::SearchIndex;
use rustdrive_postgres::{Database, DbSettings, PgSearchIndex, PgUnitOfWork};

use crate::config::Config;

pub fn database(config: &Config) -> anyhow::Result<Database> {
    let url = config
        .database_url()
        .ok_or_else(|| anyhow!("database.url is not set"))?;
    let db = Database::connect_lazy(&DbSettings {
        url: url.to_owned(),
        max_connections: config.database.max_connections,
    })?;
    super::replica::attach(db, config)
}

/// Transactions that wake event-bus subscribers after committing events.
pub fn unit_of_work(db: &Database) -> Arc<dyn UnitOfWork> {
    Arc::new(PgUnitOfWork::new(db).with_bus(super::event_bus::event_bus(db)))
}

/// Search candidates over `nodes` (design D-3.4), outside any transaction.
pub fn search_index(db: &Database) -> Arc<dyn SearchIndex> {
    Arc::new(PgSearchIndex::new(db))
}

/// Reports `db`'s pool as `pool` in `rustdrive_db_pool_connections` at every metrics scrape.
pub fn export_pool_metrics(db: &Database, pool: &'static str) {
    let db = db.clone();
    rustdrive_http::metrics::on_scrape(move || {
        db.record_pool_metrics(pool);
        Box::pin(std::future::ready(()))
    });
}
