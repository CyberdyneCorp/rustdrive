//! `BlobRepo`: blob rows, dedup by locator, exact reference counts, shredding and the
//! rotation job's batches.

use async_trait::async_trait;
use rustdrive_application::ports::BlobRepo;
use rustdrive_application::{AppError, ErrorCode};
use rustdrive_domain::{Blob, BlobId, BlobState, Cipher, KekVersion, Locator, TenantId};
use sqlx::types::Uuid;
use sqlx::types::time::OffsetDateTime;

use crate::error::db_err;
use crate::tx::PgTx;

/// A `blobs` row as stored.
struct BlobRow {
    tenant_id: Uuid,
    id: Uuid,
    locator: Option<Vec<u8>>,
    object_key: String,
    size: i64,
    refcount: i64,
    wrapped_dek: Option<Vec<u8>>,
    kek_version: i32,
    cipher: String,
    segment_size: i32,
    confidential: bool,
    state: String,
    created_at: OffsetDateTime,
}

fn corrupt(what: &'static str) -> AppError {
    AppError::internal(format!("blobs row has an invalid {what}"))
}

fn parse_state(state: &str) -> Result<BlobState, AppError> {
    [BlobState::Active, BlobState::Destroyed]
        .into_iter()
        .find(|s| s.as_str() == state)
        .ok_or_else(|| corrupt("state"))
}

impl TryFrom<BlobRow> for Blob {
    type Error = AppError;

    fn try_from(row: BlobRow) -> Result<Self, AppError> {
        Ok(Blob {
            id: BlobId::from_uuid(row.id),
            tenant: TenantId::from_uuid(row.tenant_id),
            locator: row.locator.map(Locator),
            object_key: row.object_key,
            size: u64::try_from(row.size).map_err(|_| corrupt("size"))?,
            refcount: u64::try_from(row.refcount).map_err(|_| corrupt("refcount"))?,
            wrapped_dek: row.wrapped_dek,
            kek_version: KekVersion(
                u32::try_from(row.kek_version).map_err(|_| corrupt("kek_version"))?,
            ),
            cipher: Cipher::parse(&row.cipher).ok_or_else(|| corrupt("cipher"))?,
            segment_size: u32::try_from(row.segment_size).map_err(|_| corrupt("segment_size"))?,
            confidential: row.confidential,
            state: parse_state(&row.state)?,
            created_at: row.created_at,
        })
    }
}

fn to_blob(row: Option<BlobRow>) -> Result<Option<Blob>, AppError> {
    row.map(Blob::try_from).transpose()
}

fn kek_version(version: KekVersion) -> Result<i32, AppError> {
    i32::try_from(version.0).map_err(|_| AppError::invalid("KEK version out of range"))
}

/// Unique violations other than the locator (handled by `ON CONFLICT`) mean the caller reused
/// an ID or object key.
fn insert_err(err: sqlx::Error) -> AppError {
    let unique = matches!(&err, sqlx::Error::Database(db) if db.code().as_deref() == Some("23505"));
    if unique {
        AppError::conflict("a blob with this ID or object key exists")
    } else {
        db_err(err)
    }
}

impl PgTx {
    async fn blob_exists(&mut self, tenant: TenantId, id: BlobId) -> Result<bool, AppError> {
        let found = sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM blobs WHERE tenant_id = $1 AND id = $2) AS "found!""#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        Ok(found)
    }

    /// A live blob under a destroyed KEK can never be read again: mark it destroyed, which also
    /// frees its locator, so the same content is stored afresh instead of deduped onto it.
    async fn retire_unreadable_locator(
        &mut self,
        tenant: TenantId,
        locator: &Locator,
    ) -> Result<(), AppError> {
        sqlx::query!(
            r#"UPDATE blobs b SET wrapped_dek = NULL, state = 'destroyed', locator = NULL
               FROM tenant_keks k
               WHERE b.tenant_id = $1 AND b.locator = $2
                 AND k.tenant_id = b.tenant_id AND k.version = b.kek_version
                 AND k.state = 'destroyed'"#,
            tenant.as_uuid(),
            locator.0.as_slice(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn insert_blob(&mut self, blob: &Blob) -> Result<Option<Blob>, AppError> {
        let row = sqlx::query_as!(
            BlobRow,
            r#"INSERT INTO blobs (tenant_id, id, locator, object_key, size, refcount, wrapped_dek,
                                  kek_version, cipher, segment_size, confidential, state,
                                  created_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
               ON CONFLICT (tenant_id, locator) WHERE locator IS NOT NULL DO NOTHING
               RETURNING tenant_id, id, locator, object_key, size, refcount, wrapped_dek,
                         kek_version, cipher, segment_size, confidential, state, created_at"#,
            blob.tenant.as_uuid(),
            blob.id.as_uuid(),
            blob.locator.as_ref().map(|l| l.0.as_slice()),
            blob.object_key,
            i64::try_from(blob.size).map_err(|_| AppError::invalid("blob too large"))?,
            i64::try_from(blob.refcount).map_err(|_| AppError::invalid("refcount too large"))?,
            blob.wrapped_dek.as_deref(),
            kek_version(blob.kek_version)?,
            blob.cipher.as_str(),
            i32::try_from(blob.segment_size).map_err(|_| AppError::invalid("segment size"))?,
            blob.confidential,
            blob.state.as_str(),
            blob.created_at,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(insert_err)?;
        to_blob(row)
    }
}

#[async_trait]
impl BlobRepo for PgTx {
    async fn get(&mut self, tenant: TenantId, id: BlobId) -> Result<Option<Blob>, AppError> {
        let row = sqlx::query_as!(
            BlobRow,
            r#"SELECT tenant_id, id, locator, object_key, size, refcount, wrapped_dek,
                      kek_version, cipher, segment_size, confidential, state, created_at
               FROM blobs WHERE tenant_id = $1 AND id = $2"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        to_blob(row)
    }

    /// Only readable blobs: a destroyed blob has no locator, and a blob whose KEK was
    /// destroyed is skipped.
    async fn find_by_locator(
        &mut self,
        tenant: TenantId,
        locator: &Locator,
    ) -> Result<Option<Blob>, AppError> {
        let row = sqlx::query_as!(
            BlobRow,
            r#"SELECT b.tenant_id, b.id, b.locator, b.object_key, b.size, b.refcount,
                      b.wrapped_dek, b.kek_version, b.cipher, b.segment_size, b.confidential,
                      b.state, b.created_at
               FROM blobs b
               JOIN tenant_keks k ON k.tenant_id = b.tenant_id AND k.version = b.kek_version
               WHERE b.tenant_id = $1 AND b.locator = $2
                 AND b.state = 'active' AND k.state <> 'destroyed'
               FOR UPDATE OF b"#,
            tenant.as_uuid(),
            locator.0.as_slice(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        to_blob(row)
    }

    /// `ON CONFLICT DO NOTHING` waits for a concurrent insert of the same locator; if that
    /// one commits, the existing row is read back (and locked). Unreadable blobs never take
    /// part in dedup: a destroyed blob has no locator, and one under a destroyed KEK is marked
    /// destroyed first.
    async fn insert_or_get(&mut self, blob: &Blob) -> Result<Blob, AppError> {
        if let Some(locator) = &blob.locator {
            self.retire_unreadable_locator(blob.tenant, locator).await?;
        }
        if let Some(inserted) = self.insert_blob(blob).await? {
            return Ok(inserted);
        }
        let locator = blob
            .locator
            .as_ref()
            .ok_or_else(|| AppError::internal("insert without a locator conflicted"))?;
        self.find_by_locator(blob.tenant, locator)
            .await?
            .ok_or_else(|| AppError::internal("conflicting blob vanished"))
    }

    /// Guarded so a refused update leaves the transaction usable.
    async fn add_refs(
        &mut self,
        tenant: TenantId,
        id: BlobId,
        delta: i64,
    ) -> Result<u64, AppError> {
        let count = sqlx::query_scalar!(
            r#"UPDATE blobs SET refcount = refcount + $3
               WHERE tenant_id = $1 AND id = $2 AND refcount + $3 >= 0
               RETURNING refcount"#,
            tenant.as_uuid(),
            id.as_uuid(),
            delta,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        match count {
            Some(count) => u64::try_from(count).map_err(|_| corrupt("refcount")),
            None if self.blob_exists(tenant, id).await? => Err(AppError::new(
                ErrorCode::Conflict,
                "reference count would go below zero",
            )),
            None => Err(AppError::not_found()),
        }
    }

    /// Also clears the locator, so re-uploading the same content stores a new blob instead of
    /// deduping onto the shredded one.
    async fn destroy(&mut self, tenant: TenantId, id: BlobId) -> Result<(), AppError> {
        let done = sqlx::query!(
            r#"UPDATE blobs SET wrapped_dek = NULL, state = 'destroyed', locator = NULL
               WHERE tenant_id = $1 AND id = $2"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        if done.rows_affected() == 0 {
            return Err(AppError::not_found());
        }
        Ok(())
    }

    /// Locks the batch, so a shred waits for the re-wrap transaction (or vice versa).
    async fn needing_rewrap(
        &mut self,
        tenant: TenantId,
        target: KekVersion,
        after: Option<BlobId>,
        limit: u16,
    ) -> Result<Vec<Blob>, AppError> {
        let rows = sqlx::query_as!(
            BlobRow,
            r#"SELECT tenant_id, id, locator, object_key, size, refcount, wrapped_dek,
                      kek_version, cipher, segment_size, confidential, state, created_at
               FROM blobs
               WHERE tenant_id = $1 AND state = 'active' AND kek_version <> $2
                 AND ($3::uuid IS NULL OR id > $3)
               ORDER BY id
               LIMIT $4
               FOR UPDATE"#,
            tenant.as_uuid(),
            kek_version(target)?,
            after.map(|a| a.as_uuid()) as Option<Uuid>,
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        rows.into_iter().map(Blob::try_from).collect()
    }

    /// A destroyed blob is left as it is: shredding wins over a concurrent rotation.
    async fn rewrap(
        &mut self,
        tenant: TenantId,
        id: BlobId,
        wrapped_dek: &[u8],
        version: KekVersion,
    ) -> Result<(), AppError> {
        let done = sqlx::query!(
            r#"UPDATE blobs SET wrapped_dek = $3, kek_version = $4
               WHERE tenant_id = $1 AND id = $2 AND state = 'active'"#,
            tenant.as_uuid(),
            id.as_uuid(),
            wrapped_dek,
            kek_version(version)?,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        if done.rows_affected() == 0 && !self.blob_exists(tenant, id).await? {
            return Err(AppError::not_found());
        }
        Ok(())
    }
}
