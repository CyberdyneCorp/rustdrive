//! `IpfsPinRepo`: per-file-version IPFS pin records in `ipfs_pins` (migration 0900; phase 6
//! decision C2). The schema keeps one live record per file version; the node's pin is per CID
//! and released only when no live record of the tenant names it.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::IpfsPinRepo;
use rustdrive_domain::{
    BlobId, Cid, IpfsPin, NodeId, PinId, PinState, RemotePinState, SubjectId, TenantId, Timestamp,
    VersionId,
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
    cid: Option<String>,
    state: String,
    reason: Option<String>,
    requested_by: String,
    remote_state: Option<String>,
    remote_request_id: Option<String>,
    created_at: Timestamp,
    updated_at: Timestamp,
}

impl TryFrom<Row> for IpfsPin {
    type Error = AppError;

    fn try_from(row: Row) -> Result<Self, AppError> {
        let corrupt = |what: &str| AppError::internal(format!("ipfs pin: bad {what}"));
        let remote_state = row
            .remote_state
            .map(|s| RemotePinState::parse(&s).ok_or_else(|| corrupt("remote state")))
            .transpose()?;
        Ok(IpfsPin {
            id: PinId::from_uuid(row.id),
            tenant: TenantId::from_uuid(row.tenant_id),
            node: NodeId::from_uuid(row.node_id),
            version: VersionId::from_uuid(row.version_id),
            blob: BlobId::from_uuid(row.blob_id),
            cid: row
                .cid
                .map(|c| Cid::parse(c).map_err(|_| corrupt("cid")))
                .transpose()?,
            state: PinState::parse(&row.state).ok_or_else(|| corrupt("state"))?,
            reason: row.reason,
            requested_by: SubjectId::new(row.requested_by),
            remote_state,
            remote_request_id: row.remote_request_id,
            created_at: row.created_at,
            updated_at: row.updated_at,
        })
    }
}

fn pins(rows: Vec<Row>) -> Result<Vec<IpfsPin>, AppError> {
    rows.into_iter().map(IpfsPin::try_from).collect()
}

#[async_trait]
impl IpfsPinRepo for PgTx {
    async fn insert(&mut self, pin: &IpfsPin) -> Result<(), AppError> {
        sqlx::query!(
            "INSERT INTO ipfs_pins
                 (tenant_id, id, node_id, version_id, blob_id, cid, state, reason, requested_by,
                  remote_state, remote_request_id, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
            pin.tenant.as_uuid(),
            pin.id.as_uuid(),
            pin.node.as_uuid(),
            pin.version.as_uuid(),
            pin.blob.as_uuid(),
            pin.cid.as_ref().map(Cid::as_str),
            pin.state.as_str(),
            pin.reason.as_deref(),
            pin.requested_by.as_str(),
            pin.remote_state.map(RemotePinState::as_str),
            pin.remote_request_id.as_deref(),
            pin.created_at,
            pin.updated_at,
        )
        .execute(self.conn())
        .await
        .map_err(|err| match err {
            sqlx::Error::Database(db) if db.is_unique_violation() => {
                AppError::conflict("the file version already has a live pin")
            }
            other => db_err(other),
        })?;
        Ok(())
    }

    async fn get(&mut self, tenant: TenantId, id: PinId) -> Result<Option<IpfsPin>, AppError> {
        let row = sqlx::query_as!(
            Row,
            "SELECT tenant_id, id, node_id, version_id, blob_id, cid, state, reason, requested_by,
                    remote_state, remote_request_id, created_at, updated_at
             FROM ipfs_pins WHERE tenant_id = $1 AND id = $2",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(IpfsPin::try_from).transpose()
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: PinId,
    ) -> Result<Option<IpfsPin>, AppError> {
        let row = sqlx::query_as!(
            Row,
            "SELECT tenant_id, id, node_id, version_id, blob_id, cid, state, reason, requested_by,
                    remote_state, remote_request_id, created_at, updated_at
             FROM ipfs_pins WHERE tenant_id = $1 AND id = $2 FOR UPDATE",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(IpfsPin::try_from).transpose()
    }

    async fn live_for_version(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        version: VersionId,
    ) -> Result<Option<IpfsPin>, AppError> {
        let row = sqlx::query_as!(
            Row,
            "SELECT tenant_id, id, node_id, version_id, blob_id, cid, state, reason, requested_by,
                    remote_state, remote_request_id, created_at, updated_at
             FROM ipfs_pins
             WHERE tenant_id = $1 AND node_id = $2 AND version_id = $3
               AND state IN ('pinning', 'pinned', 'unpinning')
             FOR UPDATE",
            tenant.as_uuid(),
            node.as_uuid(),
            version.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(IpfsPin::try_from).transpose()
    }

    async fn for_file(&mut self, tenant: TenantId, node: NodeId) -> Result<Vec<IpfsPin>, AppError> {
        // Every live record, and the newest ended one of each version without a live one.
        let rows = sqlx::query_as!(
            Row,
            "SELECT tenant_id, id, node_id, version_id, blob_id, cid, state, reason, requested_by,
                    remote_state, remote_request_id, created_at, updated_at
             FROM (
                 SELECT p.*, row_number() OVER (
                     PARTITION BY version_id
                     ORDER BY state IN ('pinning', 'pinned', 'unpinning') DESC,
                              created_at DESC, id DESC) AS rank
                 FROM ipfs_pins p
                 WHERE tenant_id = $1 AND node_id = $2
             ) ranked
             WHERE rank = 1 OR state IN ('pinning', 'pinned', 'unpinning')
             ORDER BY created_at DESC, id DESC",
            tenant.as_uuid(),
            node.as_uuid(),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        pins(rows)
    }

    async fn update(&mut self, pin: &IpfsPin) -> Result<bool, AppError> {
        let done = sqlx::query!(
            "UPDATE ipfs_pins
             SET cid = $3, state = $4, reason = $5, remote_state = $6, remote_request_id = $7,
                 updated_at = $8
             WHERE tenant_id = $1 AND id = $2",
            pin.tenant.as_uuid(),
            pin.id.as_uuid(),
            pin.cid.as_ref().map(Cid::as_str),
            pin.state.as_str(),
            pin.reason.as_deref(),
            pin.remote_state.map(RemotePinState::as_str),
            pin.remote_request_id.as_deref(),
            pin.updated_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }

    async fn count_live_with_cid(
        &mut self,
        tenant: TenantId,
        cid: &Cid,
        except: PinId,
    ) -> Result<u64, AppError> {
        let count = sqlx::query_scalar!(
            r#"SELECT count(*) AS "count!" FROM ipfs_pins
               WHERE tenant_id = $1 AND cid = $2 AND id <> $3
                 AND state IN ('pinning', 'pinned')"#,
            tenant.as_uuid(),
            cid.as_str(),
            except.as_uuid(),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        u64::try_from(count).map_err(AppError::internal)
    }

    /// Only tenants `active` on this shard (phase 8, T5; see `residency.rs`).
    async fn orphans(&mut self, limit: u32) -> Result<Vec<IpfsPin>, AppError> {
        let rows = sqlx::query_as!(
            Row,
            "SELECT tenant_id, id, node_id, version_id, blob_id, cid, state, reason, requested_by,
                    remote_state, remote_request_id, created_at, updated_at
             FROM ipfs_pins p
             WHERE state IN ('pinning', 'pinned', 'unpinning')
               AND tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
               AND NOT EXISTS (
                   SELECT 1 FROM versions v
                   WHERE v.tenant_id = p.tenant_id AND v.id = p.version_id)
             ORDER BY state = 'unpinning', created_at, id
             LIMIT $1",
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        pins(rows)
    }
}
