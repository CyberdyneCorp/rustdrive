//! `SiteRepo`: published sites (`sites`, migration 0904; phase 6 decision C15).
//!
//! The partial unique indexes `sites_live_slug` (one live site per slug across the
//! installation) and `sites_live_folder` (one per folder) are the uniqueness rules; their
//! violations map to `slug_taken` and `conflict`.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::SiteRepo;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_domain::{
    ArweaveId, Cid, IpnsName, KekVersion, NodeId, Site, SiteId, SiteSlug, SiteState, SiteTarget,
    SnapshotId, SubjectId, TenantId, Timestamp,
};
use uuid::Uuid;

use crate::error::db_err;
use crate::nodes::{parse_time_cursor, time_cursor};
use crate::tx::PgTx;

/// A `sites` row as selected below.
struct Row {
    tenant_id: Uuid,
    id: Uuid,
    folder_id: Uuid,
    slug: String,
    target: String,
    state: String,
    current_snapshot_id: Option<Uuid>,
    spa_fallback: bool,
    listings: bool,
    csp: Option<String>,
    custom_domain: Option<String>,
    ipns_key_sealed: Option<Vec<u8>>,
    ipns_kek_version: Option<i32>,
    ipns_name: Option<String>,
    ipfs_root_cid: Option<String>,
    arweave_manifest_id: Option<String>,
    arns_name: Option<String>,
    published_by: String,
    published_at: Timestamp,
    unpublished_at: Option<Timestamp>,
}

impl TryFrom<Row> for Site {
    type Error = AppError;

    fn try_from(row: Row) -> Result<Self, AppError> {
        let corrupt = |what: &str| AppError::internal(format!("site: bad {what}"));
        let kek_version = row
            .ipns_kek_version
            .map(|v| u32::try_from(v).map(KekVersion))
            .transpose()
            .map_err(|_| corrupt("KEK version"))?;
        Ok(Site {
            id: SiteId::from_uuid(row.id),
            tenant: TenantId::from_uuid(row.tenant_id),
            folder: NodeId::from_uuid(row.folder_id),
            slug: SiteSlug::parse(row.slug, &[]).map_err(|_| corrupt("slug"))?,
            target: SiteTarget::parse(&row.target).ok_or_else(|| corrupt("target"))?,
            state: SiteState::parse(&row.state).ok_or_else(|| corrupt("state"))?,
            current_snapshot: row.current_snapshot_id.map(SnapshotId::from_uuid),
            spa_fallback: row.spa_fallback,
            listings: row.listings,
            csp: row.csp,
            custom_domain: row.custom_domain,
            sealed_ipns_key: row.ipns_key_sealed,
            ipns_kek_version: kek_version,
            ipns_name: row
                .ipns_name
                .map(IpnsName::parse)
                .transpose()
                .map_err(|_| corrupt("IPNS name"))?,
            ipfs_root_cid: row
                .ipfs_root_cid
                .map(Cid::parse)
                .transpose()
                .map_err(|_| corrupt("root CID"))?,
            arweave_manifest_id: row
                .arweave_manifest_id
                .map(ArweaveId::parse)
                .transpose()
                .map_err(|_| corrupt("manifest ID"))?,
            arns_name: row.arns_name,
            published_by: SubjectId::new(row.published_by),
            published_at: row.published_at,
            unpublished_at: row.unpublished_at,
        })
    }
}

fn rows_to_sites(rows: Vec<Row>) -> Result<Vec<Site>, AppError> {
    rows.into_iter().map(Site::try_from).collect()
}

fn kek_version(site: &Site) -> Result<Option<i32>, AppError> {
    site.ipns_kek_version
        .map(|v| i32::try_from(v.0))
        .transpose()
        .map_err(|_| AppError::invalid("the KEK version is out of range"))
}

/// A unique violation on the live-slug index is `slug_taken`, on the live-folder index a
/// `conflict`.
#[allow(
    clippy::needless_pass_by_value,
    reason = "shaped for `map_err(write_err)`"
)]
fn write_err(err: sqlx::Error) -> AppError {
    if let sqlx::Error::Database(db) = &err
        && db.is_unique_violation()
    {
        return match db.constraint() {
            Some("sites_live_slug") => AppError::slug_taken(),
            Some("sites_live_folder") => {
                AppError::conflict("the folder already has a published site")
            }
            _ => AppError::conflict("the site already exists"),
        };
    }
    db_err(err)
}

#[async_trait]
impl SiteRepo for PgTx {
    async fn insert(&mut self, site: &Site) -> Result<(), AppError> {
        let kek_version = kek_version(site)?;
        sqlx::query!(
            "INSERT INTO sites
                 (tenant_id, id, folder_id, slug, target, state, current_snapshot_id,
                  spa_fallback, listings, csp, custom_domain, ipns_key_sealed, ipns_kek_version,
                  ipns_name, ipfs_root_cid, arweave_manifest_id, arns_name, published_by,
                  published_at, unpublished_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17,
                     $18, $19, $20)",
            site.tenant.as_uuid(),
            site.id.as_uuid(),
            site.folder.as_uuid(),
            site.slug.as_str(),
            site.target.as_str(),
            site.state.as_str(),
            site.current_snapshot.map(|s| s.as_uuid()),
            site.spa_fallback,
            site.listings,
            site.csp.as_deref(),
            site.custom_domain.as_deref(),
            site.sealed_ipns_key.as_deref(),
            kek_version,
            site.ipns_name.as_ref().map(IpnsName::as_str),
            site.ipfs_root_cid.as_ref().map(Cid::as_str),
            site.arweave_manifest_id.as_ref().map(ArweaveId::as_str),
            site.arns_name.as_deref(),
            site.published_by.as_str(),
            site.published_at,
            site.unpublished_at,
        )
        .execute(self.conn())
        .await
        .map_err(write_err)?;
        Ok(())
    }

    async fn get(&mut self, tenant: TenantId, id: SiteId) -> Result<Option<Site>, AppError> {
        let row = sqlx::query_as!(
            Row,
            "SELECT tenant_id, id, folder_id, slug, target, state, current_snapshot_id,
                    spa_fallback, listings, csp, custom_domain, ipns_key_sealed, ipns_kek_version,
                    ipns_name, ipfs_root_cid, arweave_manifest_id, arns_name, published_by,
                    published_at, unpublished_at
             FROM sites WHERE tenant_id = $1 AND id = $2",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(Site::try_from).transpose()
    }

    async fn live_for_folder(
        &mut self,
        tenant: TenantId,
        folder: NodeId,
    ) -> Result<Option<Site>, AppError> {
        let row = sqlx::query_as!(
            Row,
            "SELECT tenant_id, id, folder_id, slug, target, state, current_snapshot_id,
                    spa_fallback, listings, csp, custom_domain, ipns_key_sealed, ipns_kek_version,
                    ipns_name, ipfs_root_cid, arweave_manifest_id, arns_name, published_by,
                    published_at, unpublished_at
             FROM sites
             WHERE tenant_id = $1 AND folder_id = $2 AND state <> 'unpublished'
             FOR UPDATE",
            tenant.as_uuid(),
            folder.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(Site::try_from).transpose()
    }

    async fn by_slug(&mut self, slug: &SiteSlug) -> Result<Option<Site>, AppError> {
        let row = sqlx::query_as!(
            Row,
            "SELECT tenant_id, id, folder_id, slug, target, state, current_snapshot_id,
                    spa_fallback, listings, csp, custom_domain, ipns_key_sealed, ipns_kek_version,
                    ipns_name, ipfs_root_cid, arweave_manifest_id, arns_name, published_by,
                    published_at, unpublished_at
             FROM sites WHERE slug = $1 AND state <> 'unpublished'",
            slug.as_str(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(Site::try_from).transpose()
    }

    async fn update(&mut self, site: &Site) -> Result<bool, AppError> {
        let kek_version = kek_version(site)?;
        let done = sqlx::query!(
            "UPDATE sites
             SET slug = $3, state = $4, current_snapshot_id = $5, spa_fallback = $6,
                 listings = $7, csp = $8, custom_domain = $9, ipns_key_sealed = $10,
                 ipns_kek_version = $11, ipns_name = $12, ipfs_root_cid = $13,
                 arweave_manifest_id = $14, arns_name = $15, published_by = $16,
                 published_at = $17, unpublished_at = $18
             WHERE tenant_id = $1 AND id = $2",
            site.tenant.as_uuid(),
            site.id.as_uuid(),
            site.slug.as_str(),
            site.state.as_str(),
            site.current_snapshot.map(|s| s.as_uuid()),
            site.spa_fallback,
            site.listings,
            site.csp.as_deref(),
            site.custom_domain.as_deref(),
            site.sealed_ipns_key.as_deref(),
            kek_version,
            site.ipns_name.as_ref().map(IpnsName::as_str),
            site.ipfs_root_cid.as_ref().map(Cid::as_str),
            site.arweave_manifest_id.as_ref().map(ArweaveId::as_str),
            site.arns_name.as_deref(),
            site.published_by.as_str(),
            site.published_at,
            site.unpublished_at,
        )
        .execute(self.conn())
        .await
        .map_err(write_err)?;
        Ok(done.rows_affected() == 1)
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        publisher: Option<&SubjectId>,
        page: &PageRequest,
    ) -> Result<Page<Site>, AppError> {
        let after = page.after.as_ref().map(parse_time_cursor).transpose()?;
        let rows = sqlx::query_as!(
            Row,
            "SELECT tenant_id, id, folder_id, slug, target, state, current_snapshot_id,
                    spa_fallback, listings, csp, custom_domain, ipns_key_sealed, ipns_kek_version,
                    ipns_name, ipfs_root_cid, arweave_manifest_id, arns_name, published_by,
                    published_at, unpublished_at
             FROM sites
             WHERE tenant_id = $1 AND ($2::text IS NULL OR published_by = $2)
               AND ($3::timestamptz IS NULL OR (published_at, id) < ($3, $4::uuid))
             ORDER BY published_at DESC, id DESC
             LIMIT $5",
            tenant.as_uuid(),
            publisher.map(SubjectId::as_str),
            after.map(|(at, _)| at),
            after.map(|(_, id)| id),
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let mut sites = rows_to_sites(rows)?;
        let more = sites.len() > page.limit_usize();
        sites.truncate(page.limit_usize());
        let next = more
            .then(|| sites.last())
            .flatten()
            .map(|s| PageCursor(time_cursor(s.published_at, s.id.as_uuid())));
        Ok(Page { items: sites, next })
    }

    /// Only tenants `active` on this shard (phase 8, T5; see `residency.rs`).
    async fn published_ipfs(
        &mut self,
        after: Option<SiteId>,
        limit: u32,
    ) -> Result<Vec<Site>, AppError> {
        let rows = sqlx::query_as!(
            Row,
            "SELECT tenant_id, id, folder_id, slug, target, state, current_snapshot_id,
                    spa_fallback, listings, csp, custom_domain, ipns_key_sealed, ipns_kek_version,
                    ipns_name, ipfs_root_cid, arweave_manifest_id, arns_name, published_by,
                    published_at, unpublished_at
             FROM sites
             WHERE state = 'published' AND target = 'ipfs'
               AND tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
               AND ($1::uuid IS NULL OR id > $1)
             ORDER BY id
             LIMIT $2",
            after.map(|a| a.as_uuid()),
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        rows_to_sites(rows)
    }
}
