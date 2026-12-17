//! `VersionHistory`: reads file versions. Lists page by version number, newest first; the
//! cursor is the last number returned.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::VersionHistory;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_domain::{BlobId, NodeId, SubjectId, TenantId, Version, VersionId};
use sqlx::types::Uuid;
use sqlx::types::time::OffsetDateTime;

use crate::error::db_err;
use crate::tx::PgTx;

/// A `versions` row as stored.
pub(crate) struct VersionRow {
    pub(crate) tenant_id: Uuid,
    pub(crate) id: Uuid,
    pub(crate) node_id: Uuid,
    pub(crate) number: i32,
    pub(crate) blob_id: Uuid,
    pub(crate) size: i64,
    pub(crate) mime_type: String,
    pub(crate) label: Option<String>,
    pub(crate) keep_forever: bool,
    pub(crate) created_by: String,
    pub(crate) created_at: OffsetDateTime,
}

fn corrupt(what: &'static str) -> AppError {
    AppError::internal(format!("versions row has an invalid {what}"))
}

impl TryFrom<VersionRow> for Version {
    type Error = AppError;

    fn try_from(row: VersionRow) -> Result<Self, AppError> {
        Ok(Version {
            id: VersionId::from_uuid(row.id),
            tenant: TenantId::from_uuid(row.tenant_id),
            node: NodeId::from_uuid(row.node_id),
            number: u32::try_from(row.number).map_err(|_| corrupt("number"))?,
            blob: BlobId::from_uuid(row.blob_id),
            size: u64::try_from(row.size).map_err(|_| corrupt("size"))?,
            mime_type: row.mime_type,
            label: row.label,
            keep_forever: row.keep_forever,
            created_by: SubjectId::new(row.created_by),
            created_at: row.created_at,
        })
    }
}

/// The version number a cursor stands for; anything else is a forged or foreign cursor.
fn parse_cursor(cursor: Option<&PageCursor>) -> Result<Option<i32>, AppError> {
    cursor
        .map(|c| c.0.parse::<i32>())
        .transpose()
        .map_err(|_| AppError::invalid("invalid version page cursor"))
}

#[async_trait]
impl VersionHistory for PgTx {
    async fn get(&mut self, tenant: TenantId, id: VersionId) -> Result<Option<Version>, AppError> {
        let row = sqlx::query_as!(
            VersionRow,
            r#"SELECT tenant_id, id, node_id, number, blob_id, size, mime_type, label,
                      keep_forever, created_by, created_at
               FROM versions WHERE tenant_id = $1 AND id = $2"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(Version::try_from).transpose()
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        page: &PageRequest,
    ) -> Result<Page<Version>, AppError> {
        let before = parse_cursor(page.after.as_ref())?;
        let mut rows = sqlx::query_as!(
            VersionRow,
            r#"SELECT tenant_id, id, node_id, number, blob_id, size, mime_type, label,
                      keep_forever, created_by, created_at
               FROM versions
               WHERE tenant_id = $1 AND node_id = $2 AND ($3::integer IS NULL OR number < $3)
               ORDER BY number DESC
               LIMIT $4"#,
            tenant.as_uuid(),
            node.as_uuid(),
            before,
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let more = rows.len() > page.limit_usize();
        rows.truncate(page.limit_usize());
        let next = more
            .then(|| rows.last().map(|r| PageCursor(r.number.to_string())))
            .flatten();
        let items = rows
            .into_iter()
            .map(Version::try_from)
            .collect::<Result<_, _>>()?;
        Ok(Page { items, next })
    }

    async fn count_for_blob(&mut self, tenant: TenantId, blob: BlobId) -> Result<u64, AppError> {
        let count = sqlx::query_scalar!(
            r#"SELECT count(*) AS "count!" FROM versions WHERE tenant_id = $1 AND blob_id = $2"#,
            tenant.as_uuid(),
            blob.as_uuid(),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        u64::try_from(count).map_err(|_| AppError::internal("negative version count"))
    }
}
