//! Per-file-version Arweave archives (`arweave_archives`, phase 6 C2 and C10). Reached through
//! [`crate::uow::Tx::arweave_archives`]; the Postgres adapter is W2-ARCHIVE's.

use async_trait::async_trait;
use rustdrive_domain::{ArchiveId, ArweaveArchive, NodeId, TenantId, Timestamp};

use crate::error::AppError;

#[async_trait]
pub trait ArweaveArchiveRepo: Send {
    async fn insert(&mut self, archive: &ArweaveArchive) -> Result<(), AppError>;

    async fn get(
        &mut self,
        tenant: TenantId,
        id: ArchiveId,
    ) -> Result<Option<ArweaveArchive>, AppError>;

    /// [`Self::get`], locking the row until the transaction ends (upload and poll jobs).
    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: ArchiveId,
    ) -> Result<Option<ArweaveArchive>, AppError>;

    /// The file's archives, newest first (storage state).
    async fn for_file(
        &mut self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Vec<ArweaveArchive>, AppError>;

    /// Replaces the mutable fields (state, item and bundle IDs, confirmations, failure
    /// reason, `submitted_at`, `updated_at`). Returns whether the row exists.
    async fn update(&mut self, archive: &ArweaveArchive) -> Result<bool, AppError>;

    /// Archives still `pending` or `submitted`, last updated before `before`, that no queued
    /// or running job names: neither `arweave.upload` (payload `archive`) nor `arweave.poll`
    /// (payload `ref` = `arweave_archive`, `id`). Their job died, e.g. dead-lettered when its
    /// lease expired on its last attempt (the `arweave.reconcile` singleton). Across tenants,
    /// oldest first, at most `limit`.
    async fn orphaned(
        &mut self,
        before: Timestamp,
        limit: u32,
    ) -> Result<Vec<ArweaveArchive>, AppError>;
}
