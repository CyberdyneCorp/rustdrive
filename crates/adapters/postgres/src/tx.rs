//! [`UnitOfWork`] over one Postgres transaction.
//!
//! [`PgTx`] implements every transactional repository port, one `impl` block per file
//! (`nodes.rs` holds `impl TreeRepo for PgTx`, and so on), so each accessor returns the
//! transaction itself. Dropping a `PgTx` without committing rolls it back (sqlx issues the
//! ROLLBACK when the connection returns to the pool).

use async_trait::async_trait;
use rustdrive_application::ports::{
    BlobRepo, DriveRepo, EventReader, EventWriter, IdempotencyStore, JobQueue, RebacBackfillRepo,
    RelationshipOutbox, StarRepo, TenantRepo, TreeRepo, UploadRepo, VersionHistory, VersionWriter,
};
use rustdrive_application::{AppError, Tx, UnitOfWork};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};

use crate::Database;
use crate::error::db_err;

/// Begins transactions on the shared pool.
#[derive(Debug, Clone)]
pub struct PgUnitOfWork {
    pool: PgPool,
}

impl PgUnitOfWork {
    pub fn new(db: &Database) -> Self {
        Self {
            pool: db.pool().clone(),
        }
    }
}

#[async_trait]
impl UnitOfWork for PgUnitOfWork {
    async fn begin(&self) -> Result<Box<dyn Tx>, AppError> {
        let tx = self.pool.begin().await.map_err(db_err)?;
        Ok(Box::new(PgTx { tx }))
    }
}

/// An open READ COMMITTED transaction.
pub struct PgTx {
    tx: Transaction<'static, Postgres>,
}

impl std::fmt::Debug for PgTx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgTx").finish_non_exhaustive()
    }
}

impl PgTx {
    /// The connection the repository files run their queries on.
    pub(crate) fn conn(&mut self) -> &mut PgConnection {
        &mut self.tx
    }
}

#[async_trait]
impl Tx for PgTx {
    fn tenants(&mut self) -> &mut dyn TenantRepo {
        self
    }

    fn drives(&mut self) -> &mut dyn DriveRepo {
        self
    }

    fn tree(&mut self) -> &mut dyn TreeRepo {
        self
    }

    fn stars(&mut self) -> &mut dyn StarRepo {
        self
    }

    fn versions(&mut self) -> &mut dyn VersionWriter {
        self
    }

    fn version_history(&mut self) -> &mut dyn VersionHistory {
        self
    }

    fn blobs(&mut self) -> &mut dyn BlobRepo {
        self
    }

    fn uploads(&mut self) -> &mut dyn UploadRepo {
        self
    }

    fn events(&mut self) -> &mut dyn EventWriter {
        self
    }

    fn event_reader(&mut self) -> &mut dyn EventReader {
        self
    }

    fn jobs(&mut self) -> &mut dyn JobQueue {
        self
    }

    fn idempotency(&mut self) -> &mut dyn IdempotencyStore {
        self
    }

    fn rebac_backfill(&mut self) -> &mut dyn RebacBackfillRepo {
        self
    }

    fn outbox(&mut self) -> &mut dyn RelationshipOutbox {
        self
    }

    async fn commit(self: Box<Self>) -> Result<(), AppError> {
        self.tx.commit().await.map_err(db_err)
    }

    async fn rollback(self: Box<Self>) -> Result<(), AppError> {
        self.tx.rollback().await.map_err(db_err)
    }
}
