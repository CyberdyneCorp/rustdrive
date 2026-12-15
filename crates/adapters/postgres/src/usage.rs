//! `UsageRepo`: the usage counters (`tenant_usage`, `user_usage`, migration 1300; quotas Q9,
//! Q10).
//!
//! A change is one conditional `UPDATE` of the tenant's row, then one of the user's, in that
//! order. Under read committed a concurrent change of the same row waits for the first to end
//! and then re-checks the condition against the committed figures, so of two charges that
//! together would pass the limit the second is refused: no lock is held beyond the row's, and
//! nothing is read before it is written. The effective limit (`override_bytes`, else
//! `plan_limit_bytes`) is read from `tenant_quotas` in the same statement. Decreases are floored
//! at zero.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::{Counters, TenantUsage, UsageDelta, UsageOutcome, UsageRepo};
use rustdrive_domain::{Level, PlanName, QuotaScope, Refusal, SubjectId, TenantId, Timestamp};

use crate::error::db_err;
use crate::tx::PgTx;

/// A stored byte count: never negative (checked by the table).
fn bytes(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// A limit or cap as stored: `NULL` is unlimited.
fn limit(value: Option<i64>) -> Option<u64> {
    value.map(bytes)
}

fn level(value: i16) -> Level {
    Level::from_percent(u8::try_from(value).unwrap_or(0))
}

fn to_db(value: u64) -> Result<i64, AppError> {
    i64::try_from(value).map_err(|_| AppError::invalid("the size is too large"))
}

fn plan(value: Option<String>) -> Option<PlanName> {
    value.and_then(|name| PlanName::parse(&name).ok())
}

/// A `tenant_usage` row with the tenant's effective limit and plan.
struct TenantRow {
    logical_bytes: i64,
    reserved_bytes: i64,
    peak_bytes: i64,
    level: i16,
    reconciled_at: Option<Timestamp>,
    limit_bytes: Option<i64>,
    plan: Option<String>,
}

impl From<TenantRow> for TenantUsage {
    fn from(row: TenantRow) -> Self {
        TenantUsage {
            counters: Counters {
                logical: bytes(row.logical_bytes),
                reserved: bytes(row.reserved_bytes),
                limit: limit(row.limit_bytes),
                level: level(row.level),
            },
            peak: bytes(row.peak_bytes),
            plan: plan(row.plan),
            reconciled_at: row.reconciled_at,
        }
    }
}

/// A `user_usage` row.
struct UserRow {
    logical_bytes: i64,
    reserved_bytes: i64,
    cap_bytes: Option<i64>,
    level: i16,
}

impl From<UserRow> for Counters {
    fn from(row: UserRow) -> Self {
        Counters {
            logical: bytes(row.logical_bytes),
            reserved: bytes(row.reserved_bytes),
            limit: limit(row.cap_bytes),
            level: level(row.level),
        }
    }
}

/// The refusal of `added` bytes against `counters`.
fn refusal(scope: QuotaScope, counters: &Counters, added: u64) -> Refusal {
    Refusal {
        scope,
        limit_bytes: counters.limit.unwrap_or(0),
        used_bytes: counters.logical.saturating_add(counters.reserved),
        required_bytes: added,
    }
}

impl PgTx {
    /// The conditional change of the tenant's row; `None` when refused or without a row.
    async fn apply_tenant(
        &mut self,
        tenant: TenantId,
        delta: UsageDelta,
        enforce: bool,
        at: Timestamp,
    ) -> Result<Option<TenantUsage>, AppError> {
        let added = to_db(delta.added())?;
        let row = sqlx::query_as!(
            TenantRow,
            r#"WITH q AS (
                   SELECT COALESCE(override_bytes, plan_limit_bytes) AS lim, plan
                   FROM tenant_quotas WHERE tenant_id = $1
               )
               UPDATE tenant_usage u
               SET logical_bytes = GREATEST(0, u.logical_bytes + $2),
                   reserved_bytes = GREATEST(0, u.reserved_bytes + $3),
                   peak_bytes = GREATEST(u.peak_bytes, u.logical_bytes + $2),
                   updated_at = $6
               WHERE u.tenant_id = $1
                 AND (NOT $4 OR u.reconciled_at IS NULL
                      OR (SELECT lim FROM q) IS NULL
                      OR u.logical_bytes + u.reserved_bytes + $5 <= (SELECT lim FROM q))
               RETURNING u.logical_bytes, u.reserved_bytes, u.peak_bytes, u.level,
                         u.reconciled_at, (SELECT lim FROM q) AS limit_bytes,
                         (SELECT plan FROM q) AS plan"#,
            tenant.as_uuid(),
            delta.logical,
            delta.reserved,
            enforce,
            added,
            at,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(row.map(TenantUsage::from))
    }

    /// The conditional change of `subject`'s row, created at the first increase; `None` when
    /// refused, or for a decrease without a row.
    async fn apply_user(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        delta: UsageDelta,
        enforce: bool,
        at: Timestamp,
    ) -> Result<Option<Counters>, AppError> {
        let added = to_db(delta.added())?;
        let row = sqlx::query_as!(
            UserRow,
            r#"INSERT INTO user_usage AS u
                   (tenant_id, subject_id, logical_bytes, reserved_bytes, updated_at)
               VALUES ($1, $2, GREATEST(0, $3::bigint), GREATEST(0, $4::bigint), $7)
               ON CONFLICT (tenant_id, subject_id) DO UPDATE
               SET logical_bytes = GREATEST(0, u.logical_bytes + $3),
                   reserved_bytes = GREATEST(0, u.reserved_bytes + $4),
                   updated_at = $7
               WHERE NOT $5 OR u.cap_bytes IS NULL
                  OR u.logical_bytes + u.reserved_bytes + $6 <= u.cap_bytes
               RETURNING u.logical_bytes, u.reserved_bytes, u.cap_bytes, u.level"#,
            tenant.as_uuid(),
            subject.as_str(),
            delta.logical,
            delta.reserved,
            enforce,
            added,
            at,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(row.map(Counters::from))
    }

    /// A decrease of `subject`'s row, if it has one.
    async fn decrease_user(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        delta: UsageDelta,
        at: Timestamp,
    ) -> Result<Option<Counters>, AppError> {
        let row = sqlx::query_as!(
            UserRow,
            r#"UPDATE user_usage
               SET logical_bytes = GREATEST(0, logical_bytes + $3),
                   reserved_bytes = GREATEST(0, reserved_bytes + $4),
                   updated_at = $5
               WHERE tenant_id = $1 AND subject_id = $2
               RETURNING logical_bytes, reserved_bytes, cap_bytes, level"#,
            tenant.as_uuid(),
            subject.as_str(),
            delta.logical,
            delta.reserved,
            at,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(row.map(Counters::from))
    }

    /// The tenant's half of a change: applied, refused, or applied to a new unreconciled row
    /// when the tenant had none.
    async fn tenant_half(
        &mut self,
        tenant: TenantId,
        delta: UsageDelta,
        enforce: bool,
        at: Timestamp,
    ) -> Result<Result<TenantUsage, Refusal>, AppError> {
        if let Some(applied) = self.apply_tenant(tenant, delta, enforce, at).await? {
            return Ok(Ok(applied));
        }
        if let Some(current) = UsageRepo::tenant(self, tenant).await? {
            return Ok(Err(refusal(
                QuotaScope::Tenant,
                &current.counters,
                delta.added(),
            )));
        }
        UsageRepo::init_tenant(self, tenant, false, at).await?;
        let applied = self.apply_tenant(tenant, delta, false, at).await?;
        applied
            .map(Ok)
            .ok_or_else(|| AppError::internal("the tenant's usage row is missing"))
    }
}

#[async_trait]
impl UsageRepo for PgTx {
    async fn init_tenant(
        &mut self,
        tenant: TenantId,
        reconciled: bool,
        at: Timestamp,
    ) -> Result<(), AppError> {
        sqlx::query!(
            "INSERT INTO tenant_usage (tenant_id, reconciled_at, updated_at)
             VALUES ($1, CASE WHEN $2 THEN $3::timestamptz END, $3)
             ON CONFLICT (tenant_id) DO NOTHING",
            tenant.as_uuid(),
            reconciled,
            at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn apply(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        delta: UsageDelta,
        enforce: bool,
        at: Timestamp,
    ) -> Result<UsageOutcome, AppError> {
        let usage = match self.tenant_half(tenant, delta, enforce, at).await? {
            Ok(usage) => usage,
            Err(refused) => return Ok(UsageOutcome::Refused(refused)),
        };
        // A tenant not yet reconciled enforces no cap either.
        let enforce = enforce && usage.enforced();
        let user = if delta.logical > 0 || delta.reserved > 0 {
            let applied = self.apply_user(tenant, subject, delta, enforce, at).await?;
            if applied.is_none() {
                let current = UsageRepo::user(self, tenant, subject).await?;
                let current = current.ok_or_else(|| AppError::internal("user usage vanished"))?;
                let refused = refusal(QuotaScope::User, &current, delta.added());
                return Ok(UsageOutcome::Refused(refused));
            }
            applied
        } else {
            self.decrease_user(tenant, subject, delta, at).await?
        };
        Ok(UsageOutcome::Applied {
            tenant: usage,
            user,
        })
    }

    async fn tenant(&mut self, tenant: TenantId) -> Result<Option<TenantUsage>, AppError> {
        let row = sqlx::query_as!(
            TenantRow,
            r#"SELECT u.logical_bytes, u.reserved_bytes, u.peak_bytes, u.level, u.reconciled_at,
                      COALESCE(q.override_bytes, q.plan_limit_bytes) AS limit_bytes,
                      q.plan AS "plan?"
               FROM tenant_usage u
               LEFT JOIN tenant_quotas q ON q.tenant_id = u.tenant_id
               WHERE u.tenant_id = $1"#,
            tenant.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(row.map(TenantUsage::from))
    }

    async fn user(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
    ) -> Result<Option<Counters>, AppError> {
        let row = sqlx::query_as!(
            UserRow,
            "SELECT logical_bytes, reserved_bytes, cap_bytes, level
             FROM user_usage WHERE tenant_id = $1 AND subject_id = $2",
            tenant.as_uuid(),
            subject.as_str(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(row.map(Counters::from))
    }

    async fn set_tenant_level(&mut self, tenant: TenantId, level: Level) -> Result<(), AppError> {
        sqlx::query!(
            "UPDATE tenant_usage SET level = $2 WHERE tenant_id = $1",
            tenant.as_uuid(),
            i16::from(level.percent()),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn set_user_level(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        level: Level,
    ) -> Result<(), AppError> {
        sqlx::query!(
            "UPDATE user_usage SET level = $3 WHERE tenant_id = $1 AND subject_id = $2",
            tenant.as_uuid(),
            subject.as_str(),
            i16::from(level.percent()),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn reconcile_due(
        &mut self,
        due_before: Timestamp,
        limit: u32,
    ) -> Result<Vec<TenantId>, AppError> {
        let rows = sqlx::query_scalar!(
            r#"SELECT tenant_id AS "tenant_id!" FROM (
                   SELECT tenant_id, reconciled_at FROM tenant_usage
                   WHERE reconciled_at IS NULL
                   UNION ALL
                   (SELECT tenant_id, reconciled_at FROM tenant_usage
                    WHERE reconciled_at <= $1
                    ORDER BY reconciled_at, tenant_id
                    LIMIT $2)
               ) due
               WHERE tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
               ORDER BY reconciled_at NULLS FIRST, tenant_id"#,
            due_before,
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(rows.into_iter().map(TenantId::from_uuid).collect())
    }

    async fn reconciled(
        &mut self,
        tenant: TenantId,
        drift: UsageDelta,
        at: Timestamp,
    ) -> Result<TenantUsage, AppError> {
        sqlx::query!(
            "INSERT INTO tenant_usage (tenant_id, logical_bytes, reserved_bytes, peak_bytes,
                                       reconciled_at, updated_at)
             VALUES ($1, GREATEST($2::bigint, 0), GREATEST($3::bigint, 0),
                     GREATEST($2::bigint, 0), $4, $4)
             ON CONFLICT (tenant_id) DO UPDATE
             SET logical_bytes = GREATEST(tenant_usage.logical_bytes + $2, 0),
                 reserved_bytes = GREATEST(tenant_usage.reserved_bytes + $3, 0),
                 peak_bytes = GREATEST(tenant_usage.peak_bytes, tenant_usage.logical_bytes + $2),
                 reconciled_at = $4,
                 updated_at = $4",
            tenant.as_uuid(),
            drift.logical,
            drift.reserved,
            at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        let usage = self.tenant(tenant).await?;
        usage.ok_or_else(|| AppError::internal("the tenant's usage row is missing"))
    }

    async fn correct_user(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        drift: UsageDelta,
        at: Timestamp,
    ) -> Result<Counters, AppError> {
        let row = sqlx::query_as!(
            UserRow,
            "INSERT INTO user_usage (tenant_id, subject_id, logical_bytes, reserved_bytes,
                                     updated_at)
             VALUES ($1, $2, GREATEST($3::bigint, 0), GREATEST($4::bigint, 0), $5)
             ON CONFLICT (tenant_id, subject_id) DO UPDATE
             SET logical_bytes = GREATEST(user_usage.logical_bytes + $3, 0),
                 reserved_bytes = GREATEST(user_usage.reserved_bytes + $4, 0),
                 updated_at = $5
             RETURNING logical_bytes, reserved_bytes, cap_bytes, level",
            tenant.as_uuid(),
            subject.as_str(),
            drift.logical,
            drift.reserved,
            at,
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        Ok(Counters::from(row))
    }

    async fn delete_idle_users(&mut self, tenant: TenantId) -> Result<u64, AppError> {
        let done = sqlx::query!(
            "DELETE FROM user_usage
             WHERE tenant_id = $1 AND logical_bytes = 0 AND reserved_bytes = 0
               AND cap_bytes IS NULL",
            tenant.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected())
    }

    async fn reset_peak(&mut self, tenant: TenantId) -> Result<(), AppError> {
        sqlx::query!(
            "UPDATE tenant_usage SET peak_bytes = logical_bytes WHERE tenant_id = $1",
            tenant.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }
}
