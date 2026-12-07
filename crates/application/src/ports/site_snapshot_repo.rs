//! Immutable site snapshots and their files (`site_snapshots`, `site_snapshot_files`, phase 6
//! C15). Reached through [`crate::uow::Tx::site_snapshots`]; the Postgres adapter is
//! W2-SITES-CORE's.

use async_trait::async_trait;
use rustdrive_domain::{SitePath, SiteSnapshot, SnapshotFile, SnapshotId, TenantId};

use crate::error::AppError;

#[async_trait]
pub trait SiteSnapshotRepo: Send {
    /// Inserts a snapshot with all its files. Snapshots are never updated.
    async fn insert(
        &mut self,
        snapshot: &SiteSnapshot,
        files: &[SnapshotFile],
    ) -> Result<(), AppError>;

    async fn get(
        &mut self,
        tenant: TenantId,
        id: SnapshotId,
    ) -> Result<Option<SiteSnapshot>, AppError>;

    /// The file at `path`, if the snapshot has one.
    async fn file(
        &mut self,
        tenant: TenantId,
        snapshot: SnapshotId,
        path: &SitePath,
    ) -> Result<Option<SnapshotFile>, AppError>;

    /// Up to `limit` files whose path starts with `prefix/` (the root for an empty prefix),
    /// by path: directory listings and site builds.
    async fn files_under(
        &mut self,
        tenant: TenantId,
        snapshot: SnapshotId,
        prefix: &SitePath,
        limit: u32,
    ) -> Result<Vec<SnapshotFile>, AppError>;
}
