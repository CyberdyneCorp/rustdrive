//! `LegalHoldRepo`: holds and their targets (`legal_holds`, `legal_hold_targets`, migration
//! 1400; retention R7 to R9).
//!
//! Placing a hold, adding targets and lifting it take the tenant's `tenant_retention` row `FOR
//! UPDATE` first, so they wait for deletions in flight; the triggers of migration 1401 lock it
//! too, keep the count of active holds and stamp the release with the database's time.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_application::ports::{Departure, HoldSummary, LegalHoldRepo, RetentionRepo};
use rustdrive_domain::{
    HeldTarget, HoldId, HoldRelease, HoldTarget, HoldTargetKind, LegalHold, NodeId, SubjectId,
    TenantId, Timestamp,
};
use uuid::Uuid;

use crate::error::db_err;
use crate::nodes::{parse_time_cursor, time_cursor};
use crate::tenants::unique_is_conflict;
use crate::tx::PgTx;

struct HoldRow {
    tenant_id: Uuid,
    id: Uuid,
    name: String,
    reason: String,
    placed_by: String,
    placed_at: Timestamp,
    released_by: Option<String>,
    released_at: Option<Timestamp>,
    release_reason: Option<String>,
}

impl From<HoldRow> for LegalHold {
    fn from(row: HoldRow) -> Self {
        // All three or none (a CHECK constraint).
        let release = match (row.released_by, row.released_at, row.release_reason) {
            (Some(by), Some(at), Some(reason)) => Some(HoldRelease {
                by: SubjectId::new(by),
                at,
                reason,
            }),
            _ => None,
        };
        LegalHold {
            id: HoldId::from_uuid(row.id),
            tenant: TenantId::from_uuid(row.tenant_id),
            name: row.name,
            reason: row.reason,
            placed_by: SubjectId::new(row.placed_by),
            placed_at: row.placed_at,
            release,
        }
    }
}

struct SummaryRow {
    tenant_id: Uuid,
    id: Uuid,
    name: String,
    reason: String,
    placed_by: String,
    placed_at: Timestamp,
    released_by: Option<String>,
    released_at: Option<Timestamp>,
    release_reason: Option<String>,
    targets: i64,
    derived: i64,
}

impl From<SummaryRow> for HoldSummary {
    fn from(row: SummaryRow) -> Self {
        let count = |n: i64| u64::try_from(n).unwrap_or(0);
        HoldSummary {
            targets: count(row.targets),
            derived: count(row.derived),
            hold: LegalHold::from(HoldRow {
                tenant_id: row.tenant_id,
                id: row.id,
                name: row.name,
                reason: row.reason,
                placed_by: row.placed_by,
                placed_at: row.placed_at,
                released_by: row.released_by,
                released_at: row.released_at,
                release_reason: row.release_reason,
            }),
        }
    }
}

/// The stored target; the table's CHECK constraints make any other combination impossible.
fn target(kind: &str, node: Option<Uuid>, subject: Option<String>) -> Result<HoldTarget, AppError> {
    let corrupt = || AppError::internal(format!("legal_hold_targets: bad target `{kind}`"));
    let node = node.map(NodeId::from_uuid);
    match HoldTargetKind::parse(kind).ok_or_else(corrupt)? {
        HoldTargetKind::File => node.map(HoldTarget::File),
        HoldTargetKind::Folder => node.map(HoldTarget::Folder),
        HoldTargetKind::Drive => node.map(HoldTarget::Drive),
        HoldTargetKind::User => subject.map(|s| HoldTarget::User(SubjectId::new(s))),
    }
    .ok_or_else(corrupt)
}

/// Where a page starts: the last row's time and ID.
fn keyset(page: &PageRequest) -> Result<(Option<Timestamp>, Option<Uuid>), AppError> {
    let position = page.after.as_ref().map(parse_time_cursor).transpose()?;
    Ok(position.unzip())
}

/// The page of `rows` (one more than its limit when there is another), with the cursor `at`
/// gives for its last row.
fn page_of<T>(
    mut rows: Vec<T>,
    page: &PageRequest,
    at: impl Fn(&T) -> (Timestamp, Uuid),
) -> Page<T> {
    let more = rows.len() > page.limit_usize();
    rows.truncate(page.limit_usize());
    let last = rows.last().filter(|_| more).map(|row| {
        let (time, id) = at(row);
        PageCursor(time_cursor(time, id))
    });
    Page {
        items: rows,
        next: last,
    }
}

#[async_trait]
impl LegalHoldRepo for PgTx {
    async fn insert(&mut self, hold: &LegalHold) -> Result<(), AppError> {
        self.lock_exclusive(hold.tenant).await?;
        sqlx::query!(
            "INSERT INTO legal_holds (tenant_id, id, name, reason, placed_by, placed_at)
             VALUES ($1, $2, $3, $4, $5, $6)",
            hold.tenant.as_uuid(),
            hold.id.as_uuid(),
            hold.name,
            hold.reason,
            hold.placed_by.as_str(),
            hold.placed_at,
        )
        .execute(self.conn())
        .await
        .map_err(|e| unique_is_conflict(e, "a legal hold with this ID exists"))?;
        Ok(())
    }

    async fn get(&mut self, tenant: TenantId, id: HoldId) -> Result<Option<HoldSummary>, AppError> {
        let row = sqlx::query_as!(
            SummaryRow,
            r#"SELECT h.tenant_id, h.id, h.name, h.reason, h.placed_by, h.placed_at, h.released_by,
                      h.released_at, h.release_reason, c.targets AS "targets!",
                      c.derived AS "derived!"
               FROM legal_holds h
               CROSS JOIN LATERAL (
                   SELECT count(*) FILTER (WHERE NOT t.derived) AS targets,
                          count(*) FILTER (WHERE t.derived) AS derived
                   FROM legal_hold_targets t
                   WHERE t.tenant_id = h.tenant_id AND t.hold_id = h.id
               ) c
               WHERE h.tenant_id = $1 AND h.id = $2"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(row.map(HoldSummary::from))
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        active_only: bool,
        page: &PageRequest,
    ) -> Result<Page<HoldSummary>, AppError> {
        let (at, after) = keyset(page)?;
        let rows = sqlx::query_as!(
            SummaryRow,
            r#"SELECT h.tenant_id, h.id, h.name, h.reason, h.placed_by, h.placed_at, h.released_by,
                      h.released_at, h.release_reason, c.targets AS "targets!",
                      c.derived AS "derived!"
               FROM legal_holds h
               CROSS JOIN LATERAL (
                   SELECT count(*) FILTER (WHERE NOT t.derived) AS targets,
                          count(*) FILTER (WHERE t.derived) AS derived
                   FROM legal_hold_targets t
                   WHERE t.tenant_id = h.tenant_id AND t.hold_id = h.id
               ) c
               WHERE h.tenant_id = $1 AND (NOT $2 OR h.released_at IS NULL)
                 AND ($3::timestamptz IS NULL OR (h.placed_at, h.id) < ($3, $4))
               ORDER BY h.placed_at DESC, h.id DESC
               LIMIT $5"#,
            tenant.as_uuid(),
            active_only,
            at,
            after,
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let summaries = rows.into_iter().map(HoldSummary::from).collect();
        Ok(page_of(summaries, page, |s: &HoldSummary| {
            (s.hold.placed_at, s.hold.id.as_uuid())
        }))
    }

    async fn add_targets(
        &mut self,
        tenant: TenantId,
        id: HoldId,
        targets: &[HoldTarget],
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<Vec<HoldTarget>, AppError> {
        self.lock_exclusive(tenant).await?;
        let active = sqlx::query_scalar!(
            r#"SELECT released_at IS NULL AS "active!" FROM legal_holds
               WHERE tenant_id = $1 AND id = $2"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        if !active.ok_or_else(AppError::not_found)? {
            return Err(AppError::conflict("the legal hold is lifted"));
        }
        let mut added = Vec::new();
        for target in targets {
            let done = sqlx::query!(
                "INSERT INTO legal_hold_targets
                     (tenant_id, hold_id, kind, node_id, subject_id, added_by, added_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)
                 ON CONFLICT DO NOTHING",
                tenant.as_uuid(),
                id.as_uuid(),
                target.kind().as_str(),
                target.node().map(|n| n.as_uuid()),
                target.user().map(SubjectId::as_str),
                by.as_str(),
                at,
            )
            .execute(self.conn())
            .await
            .map_err(db_err)?;
            if done.rows_affected() > 0 {
                added.push(target.clone());
            }
        }
        Ok(added)
    }

    async fn targets(
        &mut self,
        tenant: TenantId,
        id: HoldId,
        page: &PageRequest,
    ) -> Result<Page<HeldTarget>, AppError> {
        let (at, after) = keyset(page)?;
        let rows = sqlx::query!(
            "SELECT id, kind, node_id, subject_id, derived, added_by, added_at
             FROM legal_hold_targets
             WHERE tenant_id = $1 AND hold_id = $2
               AND ($3::timestamptz IS NULL OR (added_at, id) > ($3, $4))
             ORDER BY added_at, id
             LIMIT $5",
            tenant.as_uuid(),
            id.as_uuid(),
            at,
            after,
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let held = rows
            .into_iter()
            .map(|r| {
                let held = HeldTarget {
                    target: target(&r.kind, r.node_id, r.subject_id)?,
                    derived: r.derived,
                    added_by: r.added_by.map(SubjectId::new),
                    added_at: r.added_at,
                };
                Ok((r.id, held))
            })
            .collect::<Result<Vec<_>, AppError>>()?;
        Ok(page_of(held, page, |(id, held)| (held.added_at, *id)).map(|(_, held)| held))
    }

    async fn release(
        &mut self,
        tenant: TenantId,
        id: HoldId,
        by: &SubjectId,
        reason: &str,
    ) -> Result<Option<LegalHold>, AppError> {
        self.lock_exclusive(tenant).await?;
        let row = sqlx::query_as!(
            HoldRow,
            "UPDATE legal_holds SET released_by = $3, released_at = now(), release_reason = $4
             WHERE tenant_id = $1 AND id = $2 AND released_at IS NULL
             RETURNING tenant_id, id, name, reason, placed_by, placed_at, released_by, released_at,
                       release_reason",
            tenant.as_uuid(),
            id.as_uuid(),
            by.as_str(),
            reason,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(row.map(LegalHold::from))
    }

    async fn follow_move(&mut self, departure: Departure<'_>) -> Result<Vec<HoldId>, AppError> {
        // Shared: a hold placed at the same time is either seen here or placed after the move.
        self.lock_shared(departure.tenant).await?;
        let gained = sqlx::query_scalar!(
            r#"WITH place AS (
                   SELECT n.id, n.kind, replace(n.id::text, '-', '') AS label,
                          string_to_array(n.path::text, '.') AS above,
                          string_to_array(p.path::text, '.') AS entered
                   FROM nodes n
                   JOIN nodes p ON p.tenant_id = n.tenant_id AND p.id = $3
                   WHERE n.tenant_id = $1 AND n.id = $2
               ), named AS (
                   SELECT t.hold_id, replace(t.node_id::text, '-', '') AS label
                   FROM legal_hold_targets t
                   JOIN legal_holds h ON h.tenant_id = t.tenant_id AND h.id = t.hold_id
                   WHERE t.tenant_id = $1 AND t.node_id IS NOT NULL
                     AND (h.released_at IS NULL
                          OR h.released_at > now() - rustdrive_release_grace())
               )
               INSERT INTO legal_hold_targets
                   (tenant_id, hold_id, kind, node_id, derived, added_by, added_at)
               SELECT DISTINCT $1::uuid, named.hold_id,
                      CASE place.kind WHEN 'folder' THEN 'folder' ELSE 'file' END,
                      place.id, true, $4::text, $5::timestamptz
               FROM named, place
               WHERE named.label = ANY (place.above)
                 AND NOT EXISTS (
                     SELECT 1 FROM named stays
                     WHERE stays.hold_id = named.hold_id
                       AND (stays.label = place.label OR stays.label = ANY (place.entered)))
               RETURNING hold_id"#,
            departure.tenant.as_uuid(),
            departure.node.as_uuid(),
            departure.new_parent.as_uuid(),
            departure.by.map(SubjectId::as_str),
            departure.at,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let mut holds: Vec<HoldId> = gained.into_iter().map(HoldId::from_uuid).collect();
        holds.sort_unstable();
        Ok(holds)
    }

    async fn partly_deleted(
        &mut self,
        tenant: TenantId,
        nodes: &[NodeId],
    ) -> Result<Vec<NodeId>, AppError> {
        let nodes: Vec<Uuid> = nodes.iter().map(NodeId::as_uuid).collect();
        // `nodes_purging` holds the few nodes being deleted in parts.
        let partly = sqlx::query_scalar!(
            r#"SELECT n.id FROM nodes n
               WHERE n.tenant_id = $1 AND n.id = ANY($2)
                 AND EXISTS (
                     SELECT 1 FROM nodes p
                     WHERE p.tenant_id = n.tenant_id AND p.purging
                       AND (p.path <@ n.path OR (n.kind = 'folder' AND n.path <@ p.path)))"#,
            tenant.as_uuid(),
            &nodes,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(partly.into_iter().map(NodeId::from_uuid).collect())
    }
}
