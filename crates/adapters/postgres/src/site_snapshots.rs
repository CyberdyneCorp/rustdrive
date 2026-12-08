//! `SiteSnapshotRepo`: immutable site snapshots and their files (`site_snapshots`,
//! `site_snapshot_files`, migration 0904; phase 6 decision C15).
//!
//! Paths are stored normalised (`SitePath`, no leading slash) with `COLLATE "C"`, so the files
//! under a directory are the index range `[prefix/, prefix0)` (`0` follows `/` bytewise).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::SiteSnapshotRepo;
use rustdrive_domain::{
    BlobId, NodeId, SiteId, SitePath, SiteSnapshot, SnapshotFile, SnapshotId, SubjectId, TenantId,
    Timestamp, VersionId,
};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

/// Files inserted per statement.
const INSERT_BATCH: usize = 1000;

struct SnapshotRow {
    tenant_id: Uuid,
    id: Uuid,
    site_id: Uuid,
    file_count: i32,
    total_bytes: i64,
    created_by: String,
    created_at: Timestamp,
}

impl TryFrom<SnapshotRow> for SiteSnapshot {
    type Error = AppError;

    fn try_from(row: SnapshotRow) -> Result<Self, AppError> {
        let corrupt = |what: &str| AppError::internal(format!("site snapshot: bad {what}"));
        Ok(SiteSnapshot {
            id: SnapshotId::from_uuid(row.id),
            tenant: TenantId::from_uuid(row.tenant_id),
            site: SiteId::from_uuid(row.site_id),
            file_count: u32::try_from(row.file_count).map_err(|_| corrupt("file count"))?,
            total_bytes: u64::try_from(row.total_bytes).map_err(|_| corrupt("size"))?,
            created_by: SubjectId::new(row.created_by),
            created_at: row.created_at,
        })
    }
}

struct FileRow {
    tenant_id: Uuid,
    snapshot_id: Uuid,
    path: String,
    node_id: Uuid,
    version_id: Uuid,
    blob_id: Uuid,
    size: i64,
    mime_type: String,
}

impl TryFrom<FileRow> for SnapshotFile {
    type Error = AppError;

    fn try_from(row: FileRow) -> Result<Self, AppError> {
        let corrupt = |what: &str| AppError::internal(format!("site snapshot file: bad {what}"));
        let path = SitePath::from_segments(row.path.split('/')).map_err(|_| corrupt("path"))?;
        Ok(SnapshotFile {
            tenant: TenantId::from_uuid(row.tenant_id),
            snapshot: SnapshotId::from_uuid(row.snapshot_id),
            path,
            node: NodeId::from_uuid(row.node_id),
            version: VersionId::from_uuid(row.version_id),
            blob: BlobId::from_uuid(row.blob_id),
            size: u64::try_from(row.size).map_err(|_| corrupt("size"))?,
            mime_type: row.mime_type,
        })
    }
}

fn to_i64(value: u64, what: &str) -> Result<i64, AppError> {
    i64::try_from(value).map_err(|_| AppError::invalid(format!("{what} is out of range")))
}

/// The bounds `[low, high)` of the paths under directory `prefix`; `None` for the root.
fn prefix_range(prefix: &SitePath) -> Option<(String, String)> {
    (!prefix.is_root()).then(|| {
        let p = prefix.as_str();
        (format!("{p}/"), format!("{p}0"))
    })
}

impl PgTx {
    async fn insert_files(&mut self, files: &[SnapshotFile]) -> Result<(), AppError> {
        for batch in files.chunks(INSERT_BATCH) {
            let mut tenants = Vec::with_capacity(batch.len());
            let mut snapshots = Vec::with_capacity(batch.len());
            let mut paths = Vec::with_capacity(batch.len());
            let mut nodes = Vec::with_capacity(batch.len());
            let mut versions = Vec::with_capacity(batch.len());
            let mut blobs = Vec::with_capacity(batch.len());
            let mut sizes = Vec::with_capacity(batch.len());
            let mut mimes = Vec::with_capacity(batch.len());
            for f in batch {
                tenants.push(f.tenant.as_uuid());
                snapshots.push(f.snapshot.as_uuid());
                paths.push(f.path.as_str().to_owned());
                nodes.push(f.node.as_uuid());
                versions.push(f.version.as_uuid());
                blobs.push(f.blob.as_uuid());
                sizes.push(to_i64(f.size, "the file size")?);
                mimes.push(f.mime_type.clone());
            }
            sqlx::query!(
                "INSERT INTO site_snapshot_files
                     (tenant_id, snapshot_id, path, node_id, version_id, blob_id, size, mime_type)
                 SELECT * FROM UNNEST($1::uuid[], $2::uuid[], $3::text[], $4::uuid[], $5::uuid[],
                                      $6::uuid[], $7::bigint[], $8::text[])",
                &tenants,
                &snapshots,
                &paths,
                &nodes,
                &versions,
                &blobs,
                &sizes,
                &mimes,
            )
            .execute(self.conn())
            .await
            .map_err(db_err)?;
        }
        Ok(())
    }
}

#[async_trait]
impl SiteSnapshotRepo for PgTx {
    async fn insert(
        &mut self,
        snapshot: &SiteSnapshot,
        files: &[SnapshotFile],
    ) -> Result<(), AppError> {
        let file_count = i32::try_from(snapshot.file_count)
            .map_err(|_| AppError::invalid("the file count is out of range"))?;
        sqlx::query!(
            "INSERT INTO site_snapshots
                 (tenant_id, id, site_id, file_count, total_bytes, created_by, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
            snapshot.tenant.as_uuid(),
            snapshot.id.as_uuid(),
            snapshot.site.as_uuid(),
            file_count,
            to_i64(snapshot.total_bytes, "the snapshot size")?,
            snapshot.created_by.as_str(),
            snapshot.created_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        self.insert_files(files).await
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        id: SnapshotId,
    ) -> Result<Option<SiteSnapshot>, AppError> {
        let row = sqlx::query_as!(
            SnapshotRow,
            "SELECT tenant_id, id, site_id, file_count, total_bytes, created_by, created_at
             FROM site_snapshots WHERE tenant_id = $1 AND id = $2",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(SiteSnapshot::try_from).transpose()
    }

    async fn file(
        &mut self,
        tenant: TenantId,
        snapshot: SnapshotId,
        path: &SitePath,
    ) -> Result<Option<SnapshotFile>, AppError> {
        let row = sqlx::query_as!(
            FileRow,
            "SELECT tenant_id, snapshot_id, path, node_id, version_id, blob_id, size, mime_type
             FROM site_snapshot_files
             WHERE tenant_id = $1 AND snapshot_id = $2 AND path = $3",
            tenant.as_uuid(),
            snapshot.as_uuid(),
            path.as_str(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(SnapshotFile::try_from).transpose()
    }

    async fn files_under(
        &mut self,
        tenant: TenantId,
        snapshot: SnapshotId,
        prefix: &SitePath,
        limit: u32,
    ) -> Result<Vec<SnapshotFile>, AppError> {
        let (low, high) = prefix_range(prefix).unzip();
        let rows = sqlx::query_as!(
            FileRow,
            r#"SELECT tenant_id, snapshot_id, path, node_id, version_id, blob_id, size, mime_type
               FROM site_snapshot_files
               WHERE tenant_id = $1 AND snapshot_id = $2
                 AND ($3::text IS NULL OR (path >= $3 COLLATE "C" AND path < $4 COLLATE "C"))
               ORDER BY path
               LIMIT $5"#,
            tenant.as_uuid(),
            snapshot.as_uuid(),
            low,
            high,
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        rows.into_iter().map(SnapshotFile::try_from).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_directory_is_one_bytewise_range() {
        assert_eq!(prefix_range(&SitePath::root()), None);
        let docs = SitePath::from_request("/docs").unwrap();
        let (low, high) = prefix_range(&docs).unwrap();
        assert_eq!((low.as_str(), high.as_str()), ("docs/", "docs0"));
        assert!("docs/a.html" >= low.as_str() && "docs/a.html" < high.as_str());
        assert!("docs-old/a.html" < low.as_str());
        assert!("docs0.html" >= high.as_str());
    }
}
