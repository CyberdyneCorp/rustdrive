//! Where the ports that read outside the use case's transactions run their statements
//! (`PgAuthz`, `PgSearchIndex`): the shard's pool, or a unit of work.
//!
//! A port built over the shard's pool reads whatever that database holds, so the router
//! rebuilds it over each tenant's unit of work (phase 8, T5): every read then begins behind the
//! tenant gate, on the shard the router chose, and follows a retry after `tenant_not_here` like
//! the use case's own transactions.

use std::sync::Arc;

use rustdrive_application::{AppError, ReadConsistency, ReadTx, UnitOfWork};
use sqlx::pool::PoolConnection;
use sqlx::{PgConnection, PgPool, Postgres};

use crate::error::db_err;
use crate::tx::pg_tx;

/// The pool, or a unit of work whose read transactions run the statements.
#[derive(Debug, Clone)]
pub(crate) enum ReadSource {
    Pool(PgPool),
    Uow(Arc<dyn UnitOfWork>),
}

impl ReadSource {
    /// A connection for a few statements. Through a unit of work it is a read transaction on
    /// the primary: authorization and search answer from current rows.
    pub(crate) async fn open(&self) -> Result<ReadConn, AppError> {
        match self {
            Self::Pool(pool) => Ok(ReadConn::Pooled(pool.acquire().await.map_err(db_err)?)),
            Self::Uow(uow) => Ok(ReadConn::Tx(
                uow.begin_read(ReadConsistency::Primary).await?,
            )),
        }
    }
}

/// A borrowed connection, or an open read transaction.
pub(crate) enum ReadConn {
    Pooled(PoolConnection<Postgres>),
    Tx(Box<dyn ReadTx>),
}

impl ReadConn {
    /// The connection to run the statements on.
    pub(crate) fn conn(&mut self) -> Result<&mut PgConnection, AppError> {
        match self {
            Self::Pooled(conn) => Ok(&mut **conn),
            Self::Tx(read) => Ok(pg_tx(read.repos())?.conn()),
        }
    }

    /// Returns the connection; a transaction ends (it wrote nothing).
    pub(crate) async fn finish(self) -> Result<(), AppError> {
        match self {
            Self::Pooled(_) => Ok(()),
            Self::Tx(read) => read.finish().await,
        }
    }
}
