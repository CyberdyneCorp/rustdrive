//! Unit of work: one database transaction that gives access to every transactional repository.
//!
//! A use case begins a [`Tx`], reads and writes through its repositories, appends its event and
//! enqueues follow-up jobs, then commits. Everything commits together or nothing does: an
//! upload's commit (blob reference, version, node, event, jobs) is one transaction. Dropping a
//! `Tx` without committing rolls it back.
//!
//! ```ignore
//! let mut tx = services.uow.begin().await?;
//! tx.tree().insert(&node).await?;
//! tx.events().append(&event).await?;
//! tx.commit().await?;
//! ```
//!
//! The isolation level is READ COMMITTED; use cases lock what they modify
//! (`get_for_update`) and rely on unique indexes for races between inserts. Do not begin a
//! second transaction while holding one, and do not call service ports that wait on other
//! transactions (e.g. `AuthzPort`) while holding one: check access first, then begin.

use std::fmt;

use async_trait::async_trait;

use crate::error::AppError;
use crate::ports::{
    BlobRepo, DriveRepo, EventReader, EventWriter, IdempotencyStore, JobQueue, StarRepo,
    TenantRepo, TreeRepo, UploadRepo, VersionHistory, VersionWriter,
};

#[async_trait]
pub trait UnitOfWork: Send + Sync + fmt::Debug {
    /// Begins a transaction.
    async fn begin(&self) -> Result<Box<dyn Tx>, AppError>;
}

/// An open transaction. Each accessor returns a repository bound to it.
#[async_trait]
pub trait Tx: Send {
    fn tenants(&mut self) -> &mut dyn TenantRepo;
    fn drives(&mut self) -> &mut dyn DriveRepo;
    fn tree(&mut self) -> &mut dyn TreeRepo;
    fn stars(&mut self) -> &mut dyn StarRepo;
    fn versions(&mut self) -> &mut dyn VersionWriter;
    fn version_history(&mut self) -> &mut dyn VersionHistory;
    fn blobs(&mut self) -> &mut dyn BlobRepo;
    fn uploads(&mut self) -> &mut dyn UploadRepo;
    fn events(&mut self) -> &mut dyn EventWriter;
    fn event_reader(&mut self) -> &mut dyn EventReader;
    fn jobs(&mut self) -> &mut dyn JobQueue;
    fn idempotency(&mut self) -> &mut dyn IdempotencyStore;

    /// Commits. On error nothing was written.
    async fn commit(self: Box<Self>) -> Result<(), AppError>;

    /// Rolls back explicitly (dropping the transaction does the same).
    async fn rollback(self: Box<Self>) -> Result<(), AppError>;
}
