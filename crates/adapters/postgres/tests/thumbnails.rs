//! Thumbnail records on PostgreSQL (thumbnails task 2.4): the contract the fakes pass too, with
//! the keys of migration 1500 behind it.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL`; skipped otherwise. Each test runs in its own fresh
//! database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod moves_support;

use std::sync::Arc;

use rustdrive_application::UnitOfWork;
use rustdrive_postgres::PgUnitOfWork;

use moves_support::{TestDb, shard_db};

async fn database() -> Option<(Arc<dyn UnitOfWork>, TestDb)> {
    let db = shard_db().await?;
    Some((Arc::new(PgUnitOfWork::new(&db)), db))
}

mod contract {
    rustdrive_application::thumbnail_contract_tests!(super::database());
}
