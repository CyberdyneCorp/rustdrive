//! `ShareLinkRepo`: share links in `share_links` (design D-2.6). A link is found by the SHA-256
//! of its token through the deployment-wide unique index, before any tenant is known.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::ShareLinkRepo;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_domain::{
    DriveId, LinkId, LinkRole, NodeId, ShareLink, SubjectId, TenantId, Timestamp, TokenHash,
};
use uuid::Uuid;

use crate::error::db_err;
use crate::nodes::{parse_time_cursor, time_cursor};
use crate::tx::PgTx;

/// A `share_links` row as selected below.
struct Row {
    tenant_id: Uuid,
    id: Uuid,
    drive_id: Uuid,
    node_id: Uuid,
    role: String,
    token_hash: Vec<u8>,
    password_hash: Option<String>,
    expires_at: Option<Timestamp>,
    max_downloads: Option<i32>,
    downloads: i32,
    created_by: String,
    created_at: Timestamp,
    revoked_at: Option<Timestamp>,
}

impl TryFrom<Row> for ShareLink {
    type Error = AppError;

    fn try_from(row: Row) -> Result<Self, AppError> {
        let corrupt = |what: &str| AppError::internal(format!("share link {}: bad {what}", row.id));
        let role = LinkRole::ALL
            .into_iter()
            .find(|r| r.as_str() == row.role)
            .ok_or_else(|| corrupt("role"))?;
        let token_hash = row
            .token_hash
            .as_slice()
            .try_into()
            .map_err(|_| corrupt("token hash"))?;
        Ok(ShareLink {
            id: LinkId::from_uuid(row.id),
            tenant: TenantId::from_uuid(row.tenant_id),
            drive: DriveId::from_uuid(row.drive_id),
            node: NodeId::from_uuid(row.node_id),
            role,
            token_hash: TokenHash(token_hash),
            password_hash: row.password_hash,
            expires_at: row.expires_at,
            max_downloads: row.max_downloads.map(count).transpose()?,
            downloads: count(row.downloads)?,
            created_by: SubjectId::new(row.created_by),
            created_at: row.created_at,
            revoked_at: row.revoked_at,
        })
    }
}

fn count(n: i32) -> Result<u32, AppError> {
    u32::try_from(n).map_err(|_| AppError::internal("negative share-link count"))
}

fn links(rows: Vec<Row>) -> Result<Vec<ShareLink>, AppError> {
    rows.into_iter().map(ShareLink::try_from).collect()
}

#[async_trait]
impl ShareLinkRepo for PgTx {
    async fn insert(&mut self, link: &ShareLink) -> Result<(), AppError> {
        let max_downloads = link
            .max_downloads
            .map(i32::try_from)
            .transpose()
            .map_err(|_| AppError::invalid("maxDownloads is too large"))?;
        sqlx::query!(
            r#"INSERT INTO share_links (tenant_id, id, drive_id, node_id, role, token_hash,
                   password_hash, expires_at, max_downloads, created_by, created_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)"#,
            link.tenant.as_uuid(),
            link.id.as_uuid(),
            link.drive.as_uuid(),
            link.node.as_uuid(),
            link.role.as_str(),
            &link.token_hash.0[..],
            link.password_hash.as_deref(),
            link.expires_at,
            max_downloads,
            link.created_by.as_str(),
            link.created_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn get(&mut self, tenant: TenantId, id: LinkId) -> Result<Option<ShareLink>, AppError> {
        let row = sqlx::query_as!(
            Row,
            r#"SELECT tenant_id, id, drive_id, node_id, role, token_hash, password_hash,
                      expires_at, max_downloads, downloads, created_by, created_at, revoked_at
               FROM share_links WHERE tenant_id = $1 AND id = $2"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(ShareLink::try_from).transpose()
    }

    async fn find_by_token(&mut self, hash: &TokenHash) -> Result<Option<ShareLink>, AppError> {
        let row = sqlx::query_as!(
            Row,
            r#"SELECT tenant_id, id, drive_id, node_id, role, token_hash, password_hash,
                      expires_at, max_downloads, downloads, created_by, created_at, revoked_at
               FROM share_links WHERE token_hash = $1"#,
            &hash.0[..],
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(ShareLink::try_from).transpose()
    }

    async fn list_for_node(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        page: &PageRequest,
    ) -> Result<Page<ShareLink>, AppError> {
        let (at, after) = match &page.after {
            Some(cursor) => {
                let (at, id) = parse_time_cursor(cursor)?;
                (Some(at), Some(id))
            }
            None => (None, None),
        };
        let mut rows = sqlx::query_as!(
            Row,
            r#"SELECT tenant_id, id, drive_id, node_id, role, token_hash, password_hash,
                      expires_at, max_downloads, downloads, created_by, created_at, revoked_at
               FROM share_links
               WHERE tenant_id = $1 AND node_id = $2
                 AND ($3::timestamptz IS NULL OR (created_at, id) < ($3, $4))
               ORDER BY created_at DESC, id DESC
               LIMIT $5"#,
            tenant.as_uuid(),
            node.as_uuid(),
            at,
            after,
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let more = rows.len() > page.limit_usize();
        rows.truncate(page.limit_usize());
        let next = rows
            .last()
            .filter(|_| more)
            .map(|r| PageCursor(time_cursor(r.created_at, r.id)));
        Ok(Page {
            items: links(rows)?,
            next,
        })
    }

    async fn revoke(
        &mut self,
        tenant: TenantId,
        id: LinkId,
        at: Timestamp,
    ) -> Result<bool, AppError> {
        let done = sqlx::query!(
            r#"UPDATE share_links SET revoked_at = $3
               WHERE tenant_id = $1 AND id = $2 AND revoked_at IS NULL"#,
            tenant.as_uuid(),
            id.as_uuid(),
            at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() > 0)
    }

    async fn count_download(&mut self, tenant: TenantId, id: LinkId) -> Result<bool, AppError> {
        let done = sqlx::query!(
            r#"UPDATE share_links SET downloads = downloads + 1
               WHERE tenant_id = $1 AND id = $2
                 AND (max_downloads IS NULL OR downloads < max_downloads)"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() > 0)
    }
}
