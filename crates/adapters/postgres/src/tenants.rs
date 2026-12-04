//! `TenantRepo`: tenants, their KEK versions and key rotations.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::TenantRepo;
use rustdrive_domain::{
    BlobId, Cipher, KekState, KekVersion, KeyRotation, OrgId, RotationState, SubjectId, Tenant,
    TenantId, TenantKek, Timestamp,
};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

struct TenantRow {
    id: Uuid,
    org_id: String,
    name: String,
    short_id: String,
    cipher: String,
    kms_key_id: String,
    convergence_secret_wrapped: Vec<u8>,
    locator_secret_wrapped: Vec<u8>,
    object_secret_wrapped: Vec<u8>,
    quota_bytes: Option<i64>,
    created_at: Timestamp,
}

impl TenantRow {
    fn into_tenant(self) -> Result<Tenant, AppError> {
        let cipher = Cipher::parse(&self.cipher)
            .ok_or_else(|| AppError::internal(format!("unknown cipher `{}`", self.cipher)))?;
        Ok(Tenant {
            id: TenantId::from_uuid(self.id),
            org: OrgId::new(self.org_id),
            name: self.name,
            short_id: self.short_id,
            cipher,
            kms_key_id: self.kms_key_id,
            convergence_secret_wrapped: self.convergence_secret_wrapped,
            locator_secret_wrapped: self.locator_secret_wrapped,
            object_secret_wrapped: self.object_secret_wrapped,
            quota_bytes: self.quota_bytes.map(non_negative),
            created_at: self.created_at,
        })
    }
}

struct KekRow {
    tenant_id: Uuid,
    version: i32,
    wrapped: Option<Vec<u8>>,
    kms_key_id: String,
    state: String,
    created_at: Timestamp,
}

impl KekRow {
    fn into_kek(self) -> Result<TenantKek, AppError> {
        Ok(TenantKek {
            tenant: TenantId::from_uuid(self.tenant_id),
            version: version_from(self.version),
            wrapped: self.wrapped,
            kms_key_id: self.kms_key_id,
            state: kek_state(&self.state)?,
            created_at: self.created_at,
        })
    }
}

struct RotationRow {
    tenant_id: Uuid,
    id: Uuid,
    from_version: i32,
    to_version: i32,
    state: String,
    resume_after: Option<Uuid>,
    rewrapped: i64,
    started_by: String,
    started_at: Timestamp,
    finished_at: Option<Timestamp>,
    error: Option<String>,
}

impl RotationRow {
    fn into_rotation(self) -> Result<KeyRotation, AppError> {
        Ok(KeyRotation {
            id: self.id,
            tenant: TenantId::from_uuid(self.tenant_id),
            from: version_from(self.from_version),
            to: version_from(self.to_version),
            state: rotation_state(&self.state)?,
            resume_after: self.resume_after.map(BlobId::from_uuid),
            rewrapped: non_negative(self.rewrapped),
            started_by: SubjectId::new(self.started_by),
            started_at: self.started_at,
            finished_at: self.finished_at,
            error: self.error,
        })
    }
}

#[async_trait]
impl TenantRepo for PgTx {
    async fn get(&mut self, id: TenantId) -> Result<Option<Tenant>, AppError> {
        let row = sqlx::query_as!(
            TenantRow,
            r#"SELECT id, org_id, name, short_id, cipher, kms_key_id, convergence_secret_wrapped,
                      locator_secret_wrapped, object_secret_wrapped, quota_bytes, created_at
               FROM tenants WHERE id = $1"#,
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(TenantRow::into_tenant).transpose()
    }

    async fn find_by_org(&mut self, org: &OrgId) -> Result<Option<Tenant>, AppError> {
        let row = sqlx::query_as!(
            TenantRow,
            r#"SELECT id, org_id, name, short_id, cipher, kms_key_id, convergence_secret_wrapped,
                      locator_secret_wrapped, object_secret_wrapped, quota_bytes, created_at
               FROM tenants WHERE org_id = $1"#,
            org.as_str(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(TenantRow::into_tenant).transpose()
    }

    async fn insert_if_absent(&mut self, tenant: &Tenant) -> Result<Tenant, AppError> {
        // A concurrent insert of the same organization makes this wait for that transaction;
        // once it commits, DO NOTHING applies and the lookup below sees its row.
        let inserted = sqlx::query_scalar!(
            r#"INSERT INTO tenants (id, org_id, name, short_id, cipher, kms_key_id,
                                    convergence_secret_wrapped, locator_secret_wrapped,
                                    object_secret_wrapped, quota_bytes, created_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
               ON CONFLICT (org_id) DO NOTHING
               RETURNING id"#,
            tenant.id.as_uuid(),
            tenant.org.as_str(),
            tenant.name,
            tenant.short_id,
            tenant.cipher.as_str(),
            tenant.kms_key_id,
            tenant.convergence_secret_wrapped,
            tenant.locator_secret_wrapped,
            tenant.object_secret_wrapped,
            tenant.quota_bytes.map(signed),
            tenant.created_at,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        if inserted.is_some() {
            return Ok(tenant.clone());
        }
        self.find_by_org(&tenant.org)
            .await?
            .ok_or_else(|| AppError::internal("tenant insert conflicted but no tenant exists"))
    }

    async fn active_kek(&mut self, tenant: TenantId) -> Result<Option<TenantKek>, AppError> {
        let row = sqlx::query_as!(
            KekRow,
            r#"SELECT tenant_id, version, wrapped, kms_key_id, state, created_at
               FROM tenant_keks WHERE tenant_id = $1 AND state = 'active'"#,
            tenant.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(KekRow::into_kek).transpose()
    }

    async fn kek(
        &mut self,
        tenant: TenantId,
        version: KekVersion,
    ) -> Result<Option<TenantKek>, AppError> {
        let row = sqlx::query_as!(
            KekRow,
            r#"SELECT tenant_id, version, wrapped, kms_key_id, state, created_at
               FROM tenant_keks WHERE tenant_id = $1 AND version = $2"#,
            tenant.as_uuid(),
            version_to(version),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(KekRow::into_kek).transpose()
    }

    async fn insert_kek(&mut self, kek: &TenantKek) -> Result<(), AppError> {
        sqlx::query!(
            r#"INSERT INTO tenant_keks (tenant_id, version, wrapped, kms_key_id, state, created_at)
               VALUES ($1, $2, $3, $4, $5, $6)"#,
            kek.tenant.as_uuid(),
            version_to(kek.version),
            kek.wrapped.as_deref(),
            kek.kms_key_id,
            kek.state.as_str(),
            kek.created_at,
        )
        .execute(self.conn())
        .await
        .map_err(|e| unique_is_conflict(e, "the KEK version or an active KEK exists"))?;
        Ok(())
    }

    async fn set_kek_state(
        &mut self,
        tenant: TenantId,
        version: KekVersion,
        state: KekState,
    ) -> Result<(), AppError> {
        let done = sqlx::query!(
            r#"UPDATE tenant_keks
               SET state = $3, wrapped = CASE WHEN $3 = 'destroyed' THEN NULL ELSE wrapped END
               WHERE tenant_id = $1 AND version = $2"#,
            tenant.as_uuid(),
            version_to(version),
            state.as_str(),
        )
        .execute(self.conn())
        .await
        .map_err(|e| unique_is_conflict(e, "another KEK is active"))?;
        found(done.rows_affected())
    }

    async fn insert_rotation(&mut self, rotation: &KeyRotation) -> Result<(), AppError> {
        sqlx::query!(
            r#"INSERT INTO key_rotations (tenant_id, id, from_version, to_version, state,
                                          resume_after, rewrapped, started_by, started_at,
                                          finished_at, error)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)"#,
            rotation.tenant.as_uuid(),
            rotation.id,
            version_to(rotation.from),
            version_to(rotation.to),
            rotation.state.as_str(),
            rotation.resume_after.map(|b| b.as_uuid()),
            signed(rotation.rewrapped),
            rotation.started_by.as_str(),
            rotation.started_at,
            rotation.finished_at,
            rotation.error,
        )
        .execute(self.conn())
        .await
        .map_err(|e| unique_is_conflict(e, "a key rotation is already running"))?;
        Ok(())
    }

    async fn latest_rotation(&mut self, tenant: TenantId) -> Result<Option<KeyRotation>, AppError> {
        let row = sqlx::query_as!(
            RotationRow,
            r#"SELECT tenant_id, id, from_version, to_version, state, resume_after, rewrapped,
                      started_by, started_at, finished_at, error
               FROM key_rotations WHERE tenant_id = $1
               ORDER BY (state = 'running') DESC, started_at DESC, id DESC
               LIMIT 1"#,
            tenant.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(RotationRow::into_rotation).transpose()
    }

    async fn update_rotation(&mut self, rotation: &KeyRotation) -> Result<(), AppError> {
        let done = sqlx::query!(
            r#"UPDATE key_rotations
               SET state = $3, resume_after = $4, rewrapped = $5, finished_at = $6, error = $7
               WHERE tenant_id = $1 AND id = $2"#,
            rotation.tenant.as_uuid(),
            rotation.id,
            rotation.state.as_str(),
            rotation.resume_after.map(|b| b.as_uuid()),
            signed(rotation.rewrapped),
            rotation.finished_at,
            rotation.error,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        found(done.rows_affected())
    }
}

fn found(rows: u64) -> Result<(), AppError> {
    if rows == 0 {
        Err(AppError::not_found())
    } else {
        Ok(())
    }
}

/// A unique-index violation as `conflict`; any other error through [`db_err`].
pub(crate) fn unique_is_conflict(err: sqlx::Error, detail: &'static str) -> AppError {
    let unique = matches!(&err, sqlx::Error::Database(db) if db.is_unique_violation());
    if unique {
        AppError::conflict(detail)
    } else {
        db_err(err)
    }
}

fn kek_state(value: &str) -> Result<KekState, AppError> {
    [KekState::Active, KekState::Retired, KekState::Destroyed]
        .into_iter()
        .find(|s| s.as_str() == value)
        .ok_or_else(|| AppError::internal(format!("unknown KEK state `{value}`")))
}

fn rotation_state(value: &str) -> Result<RotationState, AppError> {
    [
        RotationState::Running,
        RotationState::Completed,
        RotationState::Failed,
    ]
    .into_iter()
    .find(|s| s.as_str() == value)
    .ok_or_else(|| AppError::internal(format!("unknown rotation state `{value}`")))
}

/// Versions are at least 1 (a CHECK constraint), so the conversions cannot fail in practice.
fn version_from(v: i32) -> KekVersion {
    KekVersion(u32::try_from(v).unwrap_or_default())
}

fn version_to(v: KekVersion) -> i32 {
    i32::try_from(v.0).unwrap_or(i32::MAX)
}

/// Columns with `>= 0` CHECK constraints.
fn non_negative(v: i64) -> u64 {
    u64::try_from(v).unwrap_or_default()
}

fn signed(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}
