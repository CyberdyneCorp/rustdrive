//! [`OperatorCatalog`] over the catalog database (tui-console K12, K13): read-only queries
//! for the operator API and the operator commands.
//!
//! Pages are keyset pages: placements by organization ID, moves by `(started_at, id)`
//! descending; the cursor is the last row's key, which the HTTP layer signs. Routing keys are
//! counted by kind, never selected.

use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::operator_catalog::{
    MoveListing, MoveSummary, OperatorCatalog, PlacementFilter, RouteCounts,
};
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_application::ports::tenant_moves::{MoveId, MoveStore, TenantMove};
use rustdrive_domain::shard::{
    MoveMode, MoveStep, Placement, PlacementEpoch, PlacementState, RoutingKeyKind, ShardId,
    VerifyMode,
};
use rustdrive_domain::{OrgId, TenantId, Timestamp};
use uuid::Uuid;

use super::CatalogAdmin;
use crate::error::db_err;

/// The query counting a page's routing keys: kinds and counts only, never `key`.
pub(crate) const ROUTE_COUNTS: &str = "SELECT tenant_id, kind, count(*) FROM routing_keys
     WHERE tenant_id = ANY($1) GROUP BY tenant_id, kind";

/// The columns of a move listing: no verification, replication or lease owner.
const MOVE_SUMMARY: &str = "SELECT m.id, m.tenant_id, p.org_id, m.from_shard, m.to_shard, m.mode,
            m.verify_mode, m.step, m.started_at, m.step_started_at, m.finished_at,
            m.fence_attempts, m.estimate_seconds, m.abort_requested_at IS NOT NULL, m.error
     FROM tenant_moves m LEFT JOIN tenant_placements p ON p.tenant_id = m.tenant_id";

#[derive(sqlx::FromRow)]
struct PlacementRow {
    tenant_id: Uuid,
    org_id: String,
    short_id: String,
    shard_id: String,
    epoch: i64,
    state: String,
}

impl TryFrom<PlacementRow> for Placement {
    type Error = AppError;

    fn try_from(row: PlacementRow) -> Result<Self, AppError> {
        let corrupt = || AppError::internal(format!("invalid placement of {}", row.tenant_id));
        Ok(Placement {
            tenant: TenantId::from_uuid(row.tenant_id),
            org: OrgId::new(row.org_id),
            short_id: row.short_id,
            shard: ShardId::parse(&row.shard_id).map_err(|_| corrupt())?,
            epoch: PlacementEpoch(row.epoch),
            state: PlacementState::parse(&row.state).ok_or_else(corrupt)?,
        })
    }
}

type SummaryRow = (
    Uuid,
    Uuid,
    Option<String>,
    String,
    String,
    String,
    String,
    String,
    Timestamp,
    Timestamp,
    Option<Timestamp>,
    i32,
    Option<i64>,
    bool,
    Option<String>,
);

fn summary(row: SummaryRow) -> Result<MoveSummary, AppError> {
    let (id, tenant, org, from, to, mode, verify_mode, step, started_at, step_started_at) = (
        row.0, row.1, row.2, row.3, row.4, row.5, row.6, row.7, row.8, row.9,
    );
    let corrupt = || AppError::internal(format!("the catalog holds an invalid move {id}"));
    let shard = |s: &str| ShardId::parse(s).map_err(|_| corrupt());
    Ok(MoveSummary {
        id: MoveId(id),
        tenant: TenantId::from_uuid(tenant),
        org: org.map(OrgId::new),
        from: shard(&from)?,
        to: shard(&to)?,
        mode: MoveMode::parse(&mode).ok_or_else(corrupt)?,
        verify_mode: VerifyMode::parse(&verify_mode).ok_or_else(corrupt)?,
        step: MoveStep::parse(&step).ok_or_else(corrupt)?,
        started_at,
        step_started_at,
        finished_at: row.10,
        fence_attempts: u32::try_from(row.11).map_err(|_| corrupt())?,
        estimate_seconds: row.12.and_then(|s| u64::try_from(s).ok()),
        abort_requested: row.13,
        error: row.14,
    })
}

/// A move page's cursor: the last move's start (Unix microseconds) and ID.
fn move_cursor(m: &MoveSummary) -> PageCursor {
    let micros = m.started_at.unix_timestamp_nanos() / 1000;
    PageCursor(format!("{micros}|{}", m.id.0))
}

fn parse_move_cursor(cursor: &PageCursor) -> Result<(Timestamp, Uuid), AppError> {
    let invalid = || AppError::invalid("invalid page token");
    let (micros, id) = cursor.0.split_once('|').ok_or_else(invalid)?;
    let micros: i128 = micros.parse().map_err(|_| invalid())?;
    let at = Timestamp::from_unix_timestamp_nanos(micros * 1000).map_err(|_| invalid())?;
    Ok((at, Uuid::parse_str(id).map_err(|_| invalid())?))
}

/// Rows past `page.limit` are dropped; one more than the limit is read to know a next page
/// exists.
fn paged<T>(mut items: Vec<T>, page: &PageRequest, key: impl Fn(&T) -> PageCursor) -> Page<T> {
    if items.len() <= page.limit_usize() {
        return Page::last(items);
    }
    items.truncate(page.limit_usize());
    let next = items.last().map(key);
    Page { items, next }
}

fn listing_filter(listing: MoveListing) -> &'static str {
    match listing {
        MoveListing::Unfinished => "m.finished_at IS NULL",
        MoveListing::Finished => "m.finished_at IS NOT NULL",
        MoveListing::All => "TRUE",
    }
}

fn count(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

/// Every placement, by organization.
pub(super) async fn all_placements(pool: &sqlx::PgPool) -> Result<Vec<Placement>, AppError> {
    let rows: Vec<PlacementRow> = sqlx::query_as(
        "SELECT tenant_id, org_id, short_id, shard_id, epoch, state
         FROM tenant_placements ORDER BY org_id",
    )
    .fetch_all(pool)
    .await
    .map_err(db_err)?;
    rows.into_iter().map(Placement::try_from).collect()
}

#[async_trait]
impl OperatorCatalog for CatalogAdmin {
    async fn tenant_counts(&self) -> Result<BTreeMap<ShardId, u64>, AppError> {
        let rows: Vec<(String, i64)> =
            sqlx::query_as("SELECT shard_id, count(*) FROM tenant_placements GROUP BY shard_id")
                .fetch_all(&self.pool)
                .await
                .map_err(db_err)?;
        rows.into_iter()
            .map(|(shard, n)| {
                let id = ShardId::parse(&shard)
                    .map_err(|_| AppError::internal("the catalog holds an invalid shard ID"))?;
                Ok((id, count(n)))
            })
            .collect()
    }

    async fn placement_counts(&self) -> Result<BTreeMap<PlacementState, u64>, AppError> {
        let rows: Vec<(String, i64)> =
            sqlx::query_as("SELECT state, count(*) FROM tenant_placements GROUP BY state")
                .fetch_all(&self.pool)
                .await
                .map_err(db_err)?;
        rows.into_iter()
            .map(|(state, n)| {
                let state = PlacementState::parse(&state)
                    .ok_or_else(|| AppError::internal("unknown placement state"))?;
                Ok((state, count(n)))
            })
            .collect()
    }

    async fn placements_page(
        &self,
        filter: &PlacementFilter,
        page: &PageRequest,
    ) -> Result<Page<Placement>, AppError> {
        let rows: Vec<PlacementRow> = sqlx::query_as(
            "SELECT tenant_id, org_id, short_id, shard_id, epoch, state FROM tenant_placements
             WHERE ($1::text IS NULL OR org_id > $1)
               AND ($2::text IS NULL OR shard_id = $2)
               AND ($3::text IS NULL OR state = $3)
             ORDER BY org_id LIMIT $4",
        )
        .bind(page.after.as_ref().map(|c| c.0.as_str()))
        .bind(filter.shard.as_ref().map(ShardId::as_str))
        .bind(filter.state.map(PlacementState::as_str))
        .bind(i64::from(page.limit) + 1)
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        let placements = rows
            .into_iter()
            .map(Placement::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(paged(placements, page, |p| {
            PageCursor(p.org.as_str().to_owned())
        }))
    }

    async fn route_counts(
        &self,
        tenants: &[TenantId],
    ) -> Result<BTreeMap<TenantId, RouteCounts>, AppError> {
        let ids: Vec<Uuid> = tenants.iter().map(TenantId::as_uuid).collect();
        let rows: Vec<(Uuid, String, i64)> = sqlx::query_as(ROUTE_COUNTS)
            .bind(ids)
            .fetch_all(&self.pool)
            .await
            .map_err(db_err)?;
        let mut counts: BTreeMap<TenantId, RouteCounts> = BTreeMap::new();
        for (tenant, kind, n) in rows {
            let kind = RoutingKeyKind::parse(&kind)
                .ok_or_else(|| AppError::internal("unknown routing key kind"))?;
            counts
                .entry(TenantId::from_uuid(tenant))
                .or_default()
                .add(kind, count(n));
        }
        Ok(counts)
    }

    async fn moves_page(
        &self,
        listing: MoveListing,
        page: &PageRequest,
    ) -> Result<Page<MoveSummary>, AppError> {
        let after = page.after.as_ref().map(parse_move_cursor).transpose()?;
        let sql = format!(
            "{MOVE_SUMMARY}
             WHERE {} AND ($1::timestamptz IS NULL OR (m.started_at, m.id) < ($1, $2))
             ORDER BY m.started_at DESC, m.id DESC LIMIT $3",
            listing_filter(listing)
        );
        let rows: Vec<SummaryRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(after.map(|(at, _)| at))
            .bind(after.map(|(_, id)| id))
            .bind(i64::from(page.limit) + 1)
            .fetch_all(&self.pool)
            .await
            .map_err(db_err)?;
        let moves = rows
            .into_iter()
            .map(summary)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(paged(moves, page, move_cursor))
    }

    async fn moves_of(&self, tenant: TenantId, limit: u16) -> Result<Vec<MoveSummary>, AppError> {
        let sql = format!(
            "{MOVE_SUMMARY} WHERE m.tenant_id = $1
             ORDER BY m.started_at DESC, m.id DESC LIMIT $2"
        );
        let rows: Vec<SummaryRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(tenant.as_uuid())
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await
            .map_err(db_err)?;
        rows.into_iter().map(summary).collect()
    }

    async fn move_by_id(&self, id: MoveId) -> Result<Option<TenantMove>, AppError> {
        self.moves.get(id).await
    }

    async fn unfinished_by_step(&self) -> Result<BTreeMap<MoveStep, u64>, AppError> {
        Ok(self.moves.unfinished().await?.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_keys_are_only_ever_counted() {
        assert!(!ROUTE_COUNTS.contains("key,") && !ROUTE_COUNTS.contains(" key "));
        assert!(ROUTE_COUNTS.contains("count(*)"));
    }

    #[test]
    fn move_cursors_round_trip_at_microsecond_precision() {
        let at = time::macros::datetime!(2026-12-04 10:00:00.123456 UTC);
        let id = Uuid::from_u128(7);
        let cursor = PageCursor(format!("{}|{id}", at.unix_timestamp_nanos() / 1000));
        assert_eq!(parse_move_cursor(&cursor).unwrap(), (at, id));
        assert!(parse_move_cursor(&PageCursor("x".into())).is_err());
    }
}
