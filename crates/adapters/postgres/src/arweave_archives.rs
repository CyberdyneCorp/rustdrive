//! `ArweaveArchiveRepo`: per-file-version Arweave archives (`arweave_archives`, migration 0901;
//! phase 6 decisions C2 and C10). No foreign keys to the node, version or blob, as for pins.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::ArweaveArchiveRepo;
use rustdrive_domain::{
    ArchiveId, ArchiveMode, ArchiveState, ArweaveArchive, ArweaveId, BlobId, NodeId, SubjectId,
    TenantId, Timestamp, VersionId, Winston,
};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

struct Row {
    tenant_id: Uuid,
    id: Uuid,
    node_id: Uuid,
    version_id: Uuid,
    blob_id: Uuid,
    mode: String,
    state: String,
    cost: i64,
    item_id: Option<String>,
    bundle_tx: Option<String>,
    confirmations: i32,
    requested_by: String,
    failed_reason: Option<String>,
    created_at: Timestamp,
    submitted_at: Option<Timestamp>,
    updated_at: Timestamp,
}

impl TryFrom<Row> for ArweaveArchive {
    type Error = AppError;

    fn try_from(row: Row) -> Result<Self, AppError> {
        let corrupt = |what: &str| AppError::internal(format!("arweave archive: bad {what}"));
        let id = |value: Option<String>| -> Result<Option<ArweaveId>, AppError> {
            value
                .map(ArweaveId::parse)
                .transpose()
                .map_err(|_| corrupt("Arweave ID"))
        };
        Ok(ArweaveArchive {
            id: ArchiveId::from_uuid(row.id),
            tenant: TenantId::from_uuid(row.tenant_id),
            node: NodeId::from_uuid(row.node_id),
            version: VersionId::from_uuid(row.version_id),
            blob: BlobId::from_uuid(row.blob_id),
            mode: ArchiveMode::parse(&row.mode).ok_or_else(|| corrupt("mode"))?,
            state: ArchiveState::parse(&row.state).ok_or_else(|| corrupt("state"))?,
            cost: u64::try_from(row.cost)
                .map(Winston::new)
                .map_err(|_| corrupt("cost"))?,
            item_id: id(row.item_id)?,
            bundle_tx: id(row.bundle_tx)?,
            confirmations: u32::try_from(row.confirmations)
                .map_err(|_| corrupt("confirmations"))?,
            requested_by: SubjectId::new(row.requested_by),
            failed_reason: row.failed_reason,
            created_at: row.created_at,
            submitted_at: row.submitted_at,
            updated_at: row.updated_at,
        })
    }
}

fn cost(archive: &ArweaveArchive) -> Result<i64, AppError> {
    i64::try_from(archive.cost.get()).map_err(|_| AppError::invalid("the cost is too large"))
}

fn confirmations(archive: &ArweaveArchive) -> i32 {
    i32::try_from(archive.confirmations).unwrap_or(i32::MAX)
}

#[async_trait]
impl ArweaveArchiveRepo for PgTx {
    async fn insert(&mut self, archive: &ArweaveArchive) -> Result<(), AppError> {
        sqlx::query!(
            "INSERT INTO arweave_archives
                 (tenant_id, id, node_id, version_id, blob_id, mode, state, cost, item_id,
                  bundle_tx, confirmations, requested_by, failed_reason, created_at,
                  submitted_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)",
            archive.tenant.as_uuid(),
            archive.id.as_uuid(),
            archive.node.as_uuid(),
            archive.version.as_uuid(),
            archive.blob.as_uuid(),
            archive.mode.as_str(),
            archive.state.as_str(),
            cost(archive)?,
            archive.item_id.as_ref().map(ArweaveId::as_str),
            archive.bundle_tx.as_ref().map(ArweaveId::as_str),
            confirmations(archive),
            archive.requested_by.as_str(),
            archive.failed_reason.as_deref(),
            archive.created_at,
            archive.submitted_at,
            archive.updated_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        id: ArchiveId,
    ) -> Result<Option<ArweaveArchive>, AppError> {
        let row = sqlx::query_as!(
            Row,
            "SELECT tenant_id, id, node_id, version_id, blob_id, mode, state, cost, item_id,
                    bundle_tx, confirmations, requested_by, failed_reason, created_at,
                    submitted_at, updated_at
             FROM arweave_archives WHERE tenant_id = $1 AND id = $2",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(ArweaveArchive::try_from).transpose()
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: ArchiveId,
    ) -> Result<Option<ArweaveArchive>, AppError> {
        let row = sqlx::query_as!(
            Row,
            "SELECT tenant_id, id, node_id, version_id, blob_id, mode, state, cost, item_id,
                    bundle_tx, confirmations, requested_by, failed_reason, created_at,
                    submitted_at, updated_at
             FROM arweave_archives WHERE tenant_id = $1 AND id = $2 FOR UPDATE",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(ArweaveArchive::try_from).transpose()
    }

    async fn for_file(
        &mut self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Vec<ArweaveArchive>, AppError> {
        let rows = sqlx::query_as!(
            Row,
            "SELECT tenant_id, id, node_id, version_id, blob_id, mode, state, cost, item_id,
                    bundle_tx, confirmations, requested_by, failed_reason, created_at,
                    submitted_at, updated_at
             FROM arweave_archives WHERE tenant_id = $1 AND node_id = $2
             ORDER BY created_at DESC, id DESC",
            tenant.as_uuid(),
            node.as_uuid(),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        rows.into_iter().map(ArweaveArchive::try_from).collect()
    }

    async fn update(&mut self, archive: &ArweaveArchive) -> Result<bool, AppError> {
        let done = sqlx::query!(
            "UPDATE arweave_archives
             SET state = $3, item_id = $4, bundle_tx = $5, confirmations = $6,
                 failed_reason = $7, submitted_at = $8, updated_at = $9
             WHERE tenant_id = $1 AND id = $2",
            archive.tenant.as_uuid(),
            archive.id.as_uuid(),
            archive.state.as_str(),
            archive.item_id.as_ref().map(ArweaveId::as_str),
            archive.bundle_tx.as_ref().map(ArweaveId::as_str),
            confirmations(archive),
            archive.failed_reason.as_deref(),
            archive.submitted_at,
            archive.updated_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }

    /// Only tenants `active` on this shard (phase 8, T5; see `residency.rs`).
    async fn orphaned(
        &mut self,
        before: Timestamp,
        limit: u32,
    ) -> Result<Vec<ArweaveArchive>, AppError> {
        let rows = sqlx::query_as!(
            Row,
            r#"SELECT a.tenant_id, a.id, a.node_id, a.version_id, a.blob_id, a.mode, a.state,
                      a.cost, a.item_id, a.bundle_tx, a.confirmations, a.requested_by,
                      a.failed_reason, a.created_at, a.submitted_at, a.updated_at
               FROM arweave_archives a
               WHERE a.state IN ('pending', 'submitted') AND a.updated_at < $1
                 AND a.tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
                 AND NOT EXISTS (
                     SELECT 1 FROM jobs j
                     WHERE j.tenant_id = a.tenant_id
                       AND j.state IN ('queued', 'running')
                       AND ((j.kind = 'arweave.upload'
                             AND j.payload->>'archive' = a.id::text)
                            OR (j.kind = 'arweave.poll'
                                AND j.payload->>'ref' = 'arweave_archive'
                                AND j.payload->>'id' = a.id::text)))
               ORDER BY a.updated_at, a.id
               LIMIT $2"#,
            before,
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        rows.into_iter().map(ArweaveArchive::try_from).collect()
    }
}
