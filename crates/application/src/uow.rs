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
use crate::not_wired::NotWired;
use crate::ports::{
    AnnotationRepo, BlobRepo, CommentRepo, DriveRepo, EventReader, EventWriter, FileRequestRepo,
    GroupRepo, IdempotencyStore, JobQueue, LabelRepo, MemberDirectory, MetadataRepo,
    MetadataSchemaRepo, PermissionRepo, RebacBackfillRepo, RelationshipOutbox, ShareIndex,
    ShareLinkRepo, StarRepo, TenantRepo, TreeRepo, UploadRepo, VersionHistory, VersionWriter,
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
    /// Progress and page reads of the one-off `rebac_backfill` job.
    fn rebac_backfill(&mut self) -> &mut dyn RebacBackfillRepo;
    /// Groups and their members (decision B5).
    fn groups(&mut self) -> &mut dyn GroupRepo;
    /// The users who signed in to each tenant.
    fn members(&mut self) -> &mut dyn MemberDirectory;

    /// Relationship writes waiting for delivery to the `ReBAC` graph.
    fn outbox(&mut self) -> &mut dyn RelationshipOutbox;
    /// Direct grants on nodes.
    fn permissions(&mut self) -> &mut dyn PermissionRepo;
    /// The shared-with-me projection.
    fn share_index(&mut self) -> &mut dyn ShareIndex;
    fn share_links(&mut self) -> &mut dyn ShareLinkRepo;
    fn file_requests(&mut self) -> &mut dyn FileRequestRepo;

    // Phase 3. The defaults answer 501 until the stream owning each adapter overrides them
    // (decision C2, see `crate::not_wired`); phase-3 task 8.6 removes them.

    /// Namespaced metadata documents.
    fn metadata(&mut self) -> &mut dyn MetadataRepo {
        NotWired::get()
    }
    /// Registered JSON Schemas.
    fn metadata_schemas(&mut self) -> &mut dyn MetadataSchemaRepo {
        NotWired::get()
    }
    /// The label catalog and the labels on nodes.
    fn labels(&mut self) -> &mut dyn LabelRepo {
        NotWired::get()
    }
    fn annotations(&mut self) -> &mut dyn AnnotationRepo {
        NotWired::get()
    }
    /// Comments and their mentions.
    fn comments(&mut self) -> &mut dyn CommentRepo {
        NotWired::get()
    }

    /// Commits. On error nothing was written.
    async fn commit(self: Box<Self>) -> Result<(), AppError>;

    /// Rolls back explicitly (dropping the transaction does the same).
    async fn rollback(self: Box<Self>) -> Result<(), AppError>;
}
