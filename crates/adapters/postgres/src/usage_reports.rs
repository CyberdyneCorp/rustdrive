//! `UsageReports`: the users' figures page by page, the plan sync's state and the daily
//! snapshots (`user_usage`, `tenant_quotas`, `usage_snapshots`; quotas Q15, Q17).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_application::ports::usage_reports::UserUsage;
use rustdrive_application::ports::{DailyUsage, PlanSyncState, UsageReports, UserSort};
use rustdrive_domain::{Level, PlanName, SubjectId, TenantId, Timestamp};
use sqlx::types::time::Date;

use crate::error::db_err;
use crate::tx::PgTx;

/// A stored byte count: never negative (checked by the tables).
fn bytes(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// A keyset position: the sort key and the subject, as `<key>:<subject>`.
fn position(cursor: Option<&PageCursor>) -> Result<(Option<i64>, String), AppError> {
    let Some(cursor) = cursor else {
        return Ok((None, String::new()));
    };
    let bad = || AppError::invalid("bad page token");
    let (key, subject) = cursor.0.split_once(':').ok_or_else(bad)?;
    Ok((Some(key.parse().map_err(|_| bad())?), subject.to_owned()))
}

struct UserRow {
    subject_id: String,
    logical_bytes: i64,
    reserved_bytes: i64,
    cap_bytes: Option<i64>,
    level: i16,
    sort_key: i64,
}

impl From<&UserRow> for UserUsage {
    fn from(row: &UserRow) -> Self {
        UserUsage {
            subject: SubjectId::new(row.subject_id.clone()),
            logical: bytes(row.logical_bytes),
            reserved: bytes(row.reserved_bytes),
            cap: row.cap_bytes.map(bytes),
            level: Level::from_percent(u8::try_from(row.level).unwrap_or(0)),
        }
    }
}

struct SnapshotRow {
    day: Date,
    logical_bytes: i64,
    peak_bytes: i64,
    reserved_bytes: i64,
    physical_bytes: i64,
    versions: i64,
    plan: Option<String>,
    limit_bytes: Option<i64>,
    taken_at: Timestamp,
}

impl From<SnapshotRow> for DailyUsage {
    fn from(row: SnapshotRow) -> Self {
        DailyUsage {
            day: row.day,
            logical: bytes(row.logical_bytes),
            peak: bytes(row.peak_bytes),
            reserved: bytes(row.reserved_bytes),
            physical: bytes(row.physical_bytes),
            versions: bytes(row.versions),
            plan: row.plan.and_then(|p| PlanName::parse(&p).ok()),
            limit: row.limit_bytes.map(bytes),
            taken_at: row.taken_at,
        }
    }
}

#[async_trait]
impl UsageReports for PgTx {
    /// Keyset over `(sort key DESC, subject ASC)`; the key is the used bytes, or the cap with
    /// `-1` for none, so uncapped users come last.
    async fn users(
        &mut self,
        tenant: TenantId,
        sort: UserSort,
        page: &PageRequest,
    ) -> Result<Page<UserUsage>, AppError> {
        let (after_key, after_subject) = position(page.after.as_ref())?;
        let rows = sqlx::query_as!(
            UserRow,
            r#"SELECT subject_id, logical_bytes, reserved_bytes, cap_bytes, level,
                      CASE WHEN $2 THEN COALESCE(cap_bytes, -1) ELSE logical_bytes END
                          AS "sort_key!"
               FROM user_usage
               WHERE tenant_id = $1
                 AND ($3::bigint IS NULL
                      OR CASE WHEN $2 THEN COALESCE(cap_bytes, -1) ELSE logical_bytes END < $3
                      OR (CASE WHEN $2 THEN COALESCE(cap_bytes, -1) ELSE logical_bytes END = $3
                          AND subject_id > $4))
               ORDER BY 6 DESC, subject_id
               LIMIT $5"#,
            tenant.as_uuid(),
            sort == UserSort::Cap,
            after_key,
            after_subject,
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let more = rows.len() > page.limit_usize();
        let items: Vec<&UserRow> = rows.iter().take(page.limit_usize()).collect();
        let next = items
            .last()
            .filter(|_| more)
            .map(|last| PageCursor(format!("{}:{}", last.sort_key, last.subject_id)));
        Ok(Page {
            items: items.into_iter().map(UserUsage::from).collect(),
            next,
        })
    }

    async fn plan_sync_state(
        &mut self,
        tenant: TenantId,
    ) -> Result<Option<PlanSyncState>, AppError> {
        let row = sqlx::query!(
            "SELECT entitlement_expires_at, sync_error FROM tenant_quotas WHERE tenant_id = $1",
            tenant.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(row.map(|r| PlanSyncState {
            entitlement_expires_at: r.entitlement_expires_at,
            sync_error: r.sync_error,
        }))
    }

    async fn snapshots(
        &mut self,
        tenant: TenantId,
        from: Date,
        to: Date,
    ) -> Result<Vec<DailyUsage>, AppError> {
        let rows = sqlx::query_as!(
            SnapshotRow,
            "SELECT day, logical_bytes, peak_bytes, reserved_bytes, physical_bytes, versions, plan,
                    limit_bytes, taken_at
             FROM usage_snapshots
             WHERE tenant_id = $1 AND day BETWEEN $2 AND $3
             ORDER BY day",
            tenant.as_uuid(),
            from,
            to,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(rows.into_iter().map(DailyUsage::from).collect())
    }
}
