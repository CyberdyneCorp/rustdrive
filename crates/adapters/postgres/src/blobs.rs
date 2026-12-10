//! `BlobRepo`: blob rows, dedup by locator, exact reference counts, shredding, the rotation
//! job's batches, and blob GC's claims, object-key locks and orphan sightings (migrations 1000
//! and 1001).
//!
//! Blob GC sees only tenants `active` on this shard and writes through the tenant gate (phase 8,
//! T5, `residency.rs`): its candidates, claims, `collecting` rows, revival count, reconciled
//! tenants and orphan sightings are filtered, and the object-key lock, which every object write
//! and delete takes, refuses a tenant that is not `active` here.

use std::collections::HashSet;

use async_trait::async_trait;
use rustdrive_application::ports::BlobRepo;
use rustdrive_application::ports::blob_repo::{GcBlob, GcCursor, GcTenant, KeyRange, KeyedBlob};
use rustdrive_application::{AppError, ErrorCode};
use rustdrive_domain::{Blob, BlobId, BlobState, Cipher, KekVersion, Locator, TenantId, Timestamp};
use sqlx::types::Uuid;
use sqlx::types::time::OffsetDateTime;

use crate::error::db_err;
use crate::residency::gate_tenant;
use crate::singleton::lock_key;
use crate::tx::PgTx;

/// Advisory-lock namespace of object keys (streams.md S9), after the singleton and job-kind
/// namespaces of `singleton.rs` and the event writers' `0x5244_0003` (`events_read.rs`), which
/// streams.md S9 named by mistake: sharing it would let an object key hashing to 0 contend with
/// every event writer.
const OBJECT_KEY_NAMESPACE: i32 = 0x5244_0004;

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
    [
        BlobState::Active,
        BlobState::Destroyed,
        BlobState::Collecting,
    ]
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

/// A `blobs` row as blob GC reads it.
struct GcRow {
    tenant_id: Uuid,
    id: Uuid,
    object_key: String,
    size: i64,
    state: String,
    gc_candidate_at: Option<OffsetDateTime>,
}

impl TryFrom<GcRow> for GcBlob {
    type Error = AppError;

    fn try_from(row: GcRow) -> Result<Self, AppError> {
        Ok(GcBlob {
            tenant: TenantId::from_uuid(row.tenant_id),
            id: BlobId::from_uuid(row.id),
            object_key: row.object_key,
            size: u64::try_from(row.size).map_err(|_| corrupt("size"))?,
            state: parse_state(&row.state)?,
            marked_at: row.gc_candidate_at,
        })
    }
}

fn to_gc(rows: Vec<GcRow>) -> Result<Vec<GcBlob>, AppError> {
    rows.into_iter().map(GcBlob::try_from).collect()
}

/// The object-key lock's second key: the tenant and the key, hashed like singleton names.
fn object_lock_key(tenant: TenantId, object_key: &str) -> i32 {
    lock_key(&format!("{tenant}/{object_key}"))
}

/// The trigger of migration 1000 refuses a new reference to a blob being collected.
fn refs_err(err: sqlx::Error) -> AppError {
    let check = matches!(&err, sqlx::Error::Database(db) if db.code().as_deref() == Some("23514"));
    if check {
        AppError::conflict("the blob is being collected")
    } else {
        db_err(err)
    }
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

    /// Guarded so a refusal for going below zero leaves the transaction usable. A new
    /// reference to a blob being collected is refused by the `blobs_gc_mark` trigger instead
    /// (`conflict`), which aborts the transaction.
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
        .map_err(refs_err)?;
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
    /// deduping onto the shredded one. A blob being collected stays `collecting`.
    async fn destroy(&mut self, tenant: TenantId, id: BlobId) -> Result<(), AppError> {
        let done = sqlx::query!(
            r#"UPDATE blobs SET wrapped_dek = NULL, locator = NULL,
                      state = CASE WHEN state = 'collecting' THEN 'collecting' ELSE 'destroyed' END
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

    /// Transaction-scoped: released by the commit or rollback, so an error cannot leak it.
    /// Passes the tenant gate first (phase 8, T5): only the shard where the tenant is `active`
    /// writes or deletes its objects.
    async fn lock_object_key(
        &mut self,
        tenant: TenantId,
        object_key: &str,
    ) -> Result<(), AppError> {
        gate_tenant(self.conn(), tenant, false).await?;
        sqlx::query_scalar!(
            r#"SELECT 1 AS "locked!" FROM pg_advisory_xact_lock($1, $2)"#,
            OBJECT_KEY_NAMESPACE,
            object_lock_key(tenant, object_key),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn gc_candidates(
        &mut self,
        marked_before: Timestamp,
        after: Option<GcCursor>,
        limit: u16,
    ) -> Result<Vec<GcBlob>, AppError> {
        let rows = sqlx::query_as!(
            GcRow,
            r#"SELECT tenant_id, id, object_key, size, state, gc_candidate_at
               FROM blobs
               WHERE refcount = 0 AND gc_candidate_at <= $1 AND state <> 'collecting'
                 AND tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
                 AND ($3::timestamptz IS NULL OR (gc_candidate_at, id) > ($3, $4::uuid))
               ORDER BY gc_candidate_at, id
               LIMIT $2
               FOR UPDATE SKIP LOCKED"#,
            marked_before,
            i64::from(limit),
            after.map(|c| c.marked_at),
            after.map(|c| c.id.as_uuid()),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        to_gc(rows)
    }

    async fn claim_for_collection(
        &mut self,
        tenant: TenantId,
        ids: &[BlobId],
    ) -> Result<Vec<BlobId>, AppError> {
        let ids: Vec<Uuid> = ids.iter().map(BlobId::as_uuid).collect();
        let claimed = sqlx::query_scalar!(
            r#"UPDATE blobs SET state = 'collecting', locator = NULL
               WHERE tenant_id = $1 AND id = ANY($2) AND refcount = 0 AND state <> 'collecting'
                 AND rustdrive_gate_tenant($1, false)
               RETURNING id"#,
            tenant.as_uuid(),
            &ids,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(claimed.into_iter().map(BlobId::from_uuid).collect())
    }

    async fn collecting(&mut self, limit: u16) -> Result<Vec<GcBlob>, AppError> {
        let rows = sqlx::query_as!(
            GcRow,
            r#"SELECT tenant_id, id, object_key, size, state, gc_candidate_at
               FROM blobs
               WHERE state = 'collecting'
                 AND tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
               ORDER BY tenant_id, id
               LIMIT $1"#,
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        to_gc(rows)
    }

    async fn active_holder_of_key(
        &mut self,
        tenant: TenantId,
        object_key: &str,
    ) -> Result<Option<BlobId>, AppError> {
        let id = sqlx::query_scalar!(
            r#"SELECT id FROM blobs
               WHERE tenant_id = $1 AND object_key = $2 AND state = 'active'"#,
            tenant.as_uuid(),
            object_key,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(id.map(BlobId::from_uuid))
    }

    async fn finish_collection(&mut self, tenant: TenantId, id: BlobId) -> Result<bool, AppError> {
        let done = sqlx::query!(
            r#"DELETE FROM blobs WHERE tenant_id = $1 AND id = $2 AND state = 'collecting'"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() > 0)
    }

    async fn revived_between(
        &mut self,
        after: Timestamp,
        upto: Timestamp,
    ) -> Result<u64, AppError> {
        let count = sqlx::query_scalar!(
            r#"SELECT count(*) AS "count!" FROM blobs
               WHERE gc_revived_at > $1 AND gc_revived_at <= $2
                 AND tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')"#,
            after,
            upto,
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        u64::try_from(count).map_err(|_| AppError::internal("blobs: negative count"))
    }

    async fn gc_tenants(&mut self) -> Result<Vec<GcTenant>, AppError> {
        let rows = sqlx::query!(
            r#"SELECT id, short_id FROM tenants
               WHERE id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
               ORDER BY id"#
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(rows
            .into_iter()
            .map(|r| GcTenant {
                id: TenantId::from_uuid(r.id),
                short_id: r.short_id,
            })
            .collect())
    }

    /// Byte order (`COLLATE "C"`), as the object listing sorts, whatever the database's
    /// collation.
    async fn active_keys(
        &mut self,
        tenant: TenantId,
        range: KeyRange<'_>,
        limit: u16,
    ) -> Result<Vec<KeyedBlob>, AppError> {
        let rows = sqlx::query!(
            r#"SELECT id, object_key FROM blobs
               WHERE tenant_id = $1 AND state = 'active'
                 AND starts_with(object_key, $2)
                 AND ($3::text IS NULL OR (object_key COLLATE "C") > $3)
                 AND ($4::text IS NULL OR (object_key COLLATE "C") <= $4)
               ORDER BY (object_key COLLATE "C")
               LIMIT $5"#,
            tenant.as_uuid(),
            range.prefix,
            range.after,
            range.upto,
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(rows
            .into_iter()
            .map(|r| KeyedBlob {
                id: BlobId::from_uuid(r.id),
                object_key: r.object_key,
            })
            .collect())
    }

    async fn referenced_keys(
        &mut self,
        tenant: TenantId,
        keys: &[String],
    ) -> Result<HashSet<String>, AppError> {
        let named = sqlx::query_scalar!(
            r#"SELECT k AS "k!" FROM unnest($2::text[]) AS k
               WHERE EXISTS (SELECT 1 FROM blobs b
                             WHERE b.tenant_id = $1 AND (b.object_key COLLATE "C") = k)
                  OR EXISTS (SELECT 1 FROM uploads u
                             WHERE u.tenant_id = $1 AND u.staging_key = k)
                  OR EXISTS (SELECT 1 FROM s3_multipart_parts p
                             WHERE p.tenant_id = $1 AND p.staging_key = k)
                  OR EXISTS (SELECT 1 FROM s3_multipart_orphans o
                             WHERE o.tenant_id = $1 AND o.staging_key = k)"#,
            tenant.as_uuid(),
            keys,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(named.into_iter().collect())
    }

    async fn sight_orphans(
        &mut self,
        tenant: TenantId,
        keys: &[String],
        now: Timestamp,
    ) -> Result<Vec<(String, Timestamp)>, AppError> {
        let rows = sqlx::query!(
            r#"INSERT INTO blob_orphan_sightings (tenant_id, object_key, first_seen_at, last_seen_at)
               SELECT $1, k, $3, $3 FROM unnest($2::text[]) AS k
               WHERE rustdrive_gate_tenant($1, false)
               ON CONFLICT (tenant_id, object_key) DO UPDATE
                   SET last_seen_at = GREATEST(blob_orphan_sightings.last_seen_at,
                                               EXCLUDED.last_seen_at)
               RETURNING object_key, first_seen_at"#,
            tenant.as_uuid(),
            keys,
            now,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(rows
            .into_iter()
            .map(|r| (r.object_key, r.first_seen_at))
            .collect())
    }

    async fn forget_orphan(&mut self, tenant: TenantId, object_key: &str) -> Result<(), AppError> {
        sqlx::query!(
            r#"DELETE FROM blob_orphan_sightings WHERE tenant_id = $1 AND object_key = $2"#,
            tenant.as_uuid(),
            object_key,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn prune_orphan_sightings(
        &mut self,
        tenant: TenantId,
        seen_before: Timestamp,
    ) -> Result<u64, AppError> {
        let done = sqlx::query!(
            r#"DELETE FROM blob_orphan_sightings
               WHERE tenant_id = $1 AND last_seen_at < $2 AND rustdrive_gate_tenant($1, false)"#,
            tenant.as_uuid(),
            seen_before,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected())
    }
}
