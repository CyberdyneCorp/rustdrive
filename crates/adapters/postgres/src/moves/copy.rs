//! Copying one table of a tenant from the source shard to the destination (decision T17).
//!
//! The source must hold the tenant `fenced` (nothing writes it) and the destination
//! `importing` (nothing reads it there); anything else is 409 `conflict`, so a copy can never
//! overwrite a tenant the destination serves. Each side checks its residency inside the
//! transaction that reads or writes the rows, through `rustdrive_hold_residency` (migration
//! 1121), which keeps the row locked `FOR SHARE` until commit: an abort or an unfence that
//! changes the residency waits for the copy, and a copy that starts after it is refused.
//!
//! A copy first deletes what the destination holds of the tenant in this table's group (a
//! repeated copy does not duplicate rows); the copy of the first table, where a resumed copy
//! step starts over, deletes what the destination holds of the tenant in every copied table,
//! children first. Then it streams the rows with binary `COPY`:
//!
//! ```text
//! source:      COPY (SELECT <columns> FROM <table> WHERE <key> = '<tenant>') TO STDOUT (FORMAT binary)
//! destination: COPY <table> (<columns>) FROM STDIN (FORMAT binary)
//! ```
//!
//! in one destination transaction with `rustdrive.tenant_import = on` (the event import
//! trigger marks events `moved_in`, the audit enqueue trigger stays quiet). The column lists
//! are explicit and must match on both shards, name for name and type for type: binary `COPY`
//! carries no column names, and equal migration sets (checked by the move's `planned` step)
//! guarantee equal types. Audit tables go through the destination's audit role, entries in
//! chain order, so the link trigger re-checks each one as it arrives. The relationship outbox
//! streams in `id` order without its `id`, which the destination draws anew in that order. A
//! table tied to the previous one by a deferred foreign key cycle (the manifest's `with` list)
//! is copied in the same transaction; copying it on its own reports what that copy wrote.
//!
//! The destination's old audit rows go through the departed purge function, which refuses a
//! shard that served the tenant less than the retention ago: moving a tenant back onto a shard
//! it left within the retention is 409 `conflict`.
//!
//! An online move cancels a copy under its fence when the fence budget runs out (phase 9,
//! L16). A cancelled (or failed) copy closes its connections instead of returning them to
//! their pools ([`Guarded`]): one left inside a `COPY` or a transaction would fail the next
//! caller's statements.

use futures::StreamExt;
use rustdrive_application::AppError;
use rustdrive_application::ports::tenant_mover::CopiedRows;
use rustdrive_domain::TenantId;
use sqlx::PgConnection;
use sqlx::pool::PoolConnection;
use sqlx::postgres::Postgres;

use std::ops::{Deref, DerefMut};
use std::time::Duration;

use super::manifest::{self, Entry, MANIFEST, Purge};
use super::{Column, MoverShard, column_list, ident, shard_err};

/// A table's copy: its manifest entry and the columns both shards agree on.
struct Plan {
    entry: &'static Entry,
    columns: Vec<Column>,
}

/// The shards of one copy and the retention the destination's old audit rows are held to.
pub(super) struct Sides<'a> {
    pub from: &'a MoverShard,
    pub to: &'a MoverShard,
    pub retention: Duration,
}

/// A pooled connection that goes back to its pool only once [`Guarded::release`]d: dropped
/// before (the work using it failed or was cancelled), it is closed, since it may still be
/// inside a `COPY` or a transaction.
struct Guarded {
    conn: PoolConnection<Postgres>,
    released: bool,
}

impl Guarded {
    async fn acquire(pool: &sqlx::PgPool) -> Result<Self, AppError> {
        let conn = pool.acquire().await.map_err(shard_err)?;
        Ok(Self {
            conn,
            released: false,
        })
    }

    /// The work finished: the connection is clean and goes back to its pool.
    fn release(mut self) {
        self.released = true;
    }
}

impl Deref for Guarded {
    type Target = PoolConnection<Postgres>;

    fn deref(&self) -> &Self::Target {
        &self.conn
    }
}

impl DerefMut for Guarded {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.conn
    }
}

impl Drop for Guarded {
    fn drop(&mut self) {
        if !self.released {
            self.conn.close_on_drop();
        }
    }
}

pub(super) async fn copy_table(
    sides: &Sides<'_>,
    tenant: TenantId,
    entry: &'static Entry,
) -> Result<CopiedRows, AppError> {
    let to = sides.to;
    let mut dst = Guarded::acquire(&to.api).await?;
    if manifest::copied_with(entry.table).is_some() {
        let rows = count(&mut dst, tenant, entry).await?;
        dst.release();
        return Ok(CopiedRows(rows));
    }
    let mut src = Guarded::acquire(&sides.from.api).await?;
    let mut plans = Vec::new();
    for member in group(entry) {
        plans.push(plan(&mut src, &mut dst, member).await?);
    }
    clear(&mut dst, tenant, entry, sides.retention).await?;
    dst.release();
    let rows = stream(&mut src, to, tenant, &plans).await?;
    src.release();
    Ok(CopiedRows(rows))
}

/// `entry` and the tables its copy writes with it.
fn group(entry: &'static Entry) -> Vec<&'static Entry> {
    let members = entry.with.iter().filter_map(|t| manifest::entry_of(t));
    std::iter::once(entry).chain(members).collect()
}

/// Locks `tenant`'s residency on the shard `conn` reaches until the transaction ends; 409
/// `conflict` unless it is `state`.
async fn hold(
    conn: &mut PgConnection,
    tenant: TenantId,
    state: &str,
    side: &str,
) -> Result<(), AppError> {
    let found: Option<String> = sqlx::query_scalar("SELECT rustdrive_hold_residency($1)")
        .bind(tenant.as_uuid())
        .fetch_one(conn)
        .await
        .map_err(shard_err)?;
    if found.as_deref() == Some(state) {
        return Ok(());
    }
    Err(AppError::conflict(format!(
        "the tenant is {} on the {side} shard; a copy needs it {state}",
        found.as_deref().unwrap_or("absent")
    )))
}

/// The columns of `entry` on the source, refused (409) unless the destination has the same;
/// a renumbered identity is left for the destination to draw.
async fn plan(
    src: &mut PgConnection,
    dst: &mut PgConnection,
    entry: &'static Entry,
) -> Result<Plan, AppError> {
    let mut columns = super::columns(src, entry.table).await?;
    let mut theirs = super::columns(dst, entry.table).await?;
    let mut ours = columns.clone();
    ours.sort();
    theirs.sort();
    if columns.is_empty() || ours != theirs {
        return Err(AppError::conflict(format!(
            "table {} differs between the shards: both need the same migrations",
            entry.table
        )));
    }
    columns.retain(|(name, _)| entry.renumbered() != Some(name.as_str()));
    Ok(Plan { entry, columns })
}

/// How many rows of `tenant` the destination holds in `entry`'s table.
async fn count(conn: &mut PgConnection, tenant: TenantId, entry: &Entry) -> Result<u64, AppError> {
    let sql = format!(
        "SELECT count(*) FROM {} WHERE {} = $1",
        ident(entry.table),
        ident(entry.key())
    );
    let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(tenant.as_uuid())
        .fetch_one(conn)
        .await
        .map_err(shard_err)?;
    Ok(u64::try_from(n).unwrap_or_default())
}

/// The tables a copy of `entry` clears on the destination, children first: every copied table
/// when `entry` is the first (a copy step starting over), its group otherwise.
fn cleared(entry: &'static Entry) -> Vec<&'static Entry> {
    let first = MANIFEST.iter().find(|e| e.copied());
    let tables = if first == Some(entry) {
        MANIFEST.iter().filter(|e| e.copied()).collect()
    } else {
        group(entry)
    };
    tables.into_iter().rev().collect()
}

/// Deletes what the destination holds of `tenant` in the tables [`cleared`] names, in one
/// transaction that holds the destination `importing`.
async fn clear(
    conn: &mut PoolConnection<Postgres>,
    tenant: TenantId,
    entry: &'static Entry,
    retention: Duration,
) -> Result<(), AppError> {
    let mut tx = sqlx::Connection::begin(&mut **conn)
        .await
        .map_err(shard_err)?;
    hold(&mut tx, tenant, "importing", "destination").await?;
    let tables = cleared(entry);
    if tables.iter().any(|e| e.purge == Purge::Audit) {
        clear_audit(&mut tx, tenant, retention).await?;
    }
    for entry in tables.iter().filter(|e| e.purge != Purge::Audit) {
        let sql = format!(
            "DELETE FROM {} WHERE {} = $1",
            ident(entry.table),
            ident(entry.key())
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(tenant.as_uuid())
            .execute(&mut *tx)
            .await
            .map_err(shard_err)?;
    }
    tx.commit().await.map_err(shard_err)
}

/// The tenant's audit rows on an `importing` destination, through the purge function (the
/// audit tables refuse every other `DELETE`); 409 `conflict` when the shard served the tenant
/// less than the retention ago, so its old chain may not go yet.
async fn clear_audit(
    conn: &mut PgConnection,
    tenant: TenantId,
    retention: Duration,
) -> Result<(), AppError> {
    let purgeable: bool =
        sqlx::query_scalar("SELECT rustdrive_departed_purgeable($1, make_interval(secs => $2))")
            .bind(tenant.as_uuid())
            .bind(retention.as_secs_f64())
            .fetch_one(&mut *conn)
            .await
            .map_err(shard_err)?;
    if !purgeable {
        return Err(AppError::conflict(
            "the destination served the tenant less than the source retention ago",
        ));
    }
    loop {
        let deleted: i64 = sqlx::query_scalar(
            "SELECT rustdrive_purge_departed_audit($1, make_interval(secs => $2), 100000)",
        )
        .bind(tenant.as_uuid())
        .bind(retention.as_secs_f64())
        .fetch_one(&mut *conn)
        .await
        .map_err(shard_err)?;
        if deleted == 0 {
            return Ok(());
        }
    }
}

/// Copies every planned table in one destination transaction, reading inside one source
/// transaction, each holding its side's residency; returns the rows of the first.
async fn stream(
    src: &mut PgConnection,
    to: &MoverShard,
    tenant: TenantId,
    plans: &[Plan],
) -> Result<u64, AppError> {
    let pool = if plans.iter().any(|p| p.entry.audited()) {
        &to.audit
    } else {
        &to.api
    };
    let mut source = sqlx::Connection::begin(&mut *src)
        .await
        .map_err(shard_err)?;
    hold(&mut source, tenant, "fenced", "source").await?;
    let mut dst = Guarded::acquire(pool).await?;
    let mut tx = sqlx::Connection::begin(&mut **dst)
        .await
        .map_err(shard_err)?;
    hold(&mut tx, tenant, "importing", "destination").await?;
    sqlx::query("SELECT set_config('rustdrive.tenant_import', 'on', true)")
        .execute(&mut *tx)
        .await
        .map_err(shard_err)?;
    let mut first = None;
    for plan in plans {
        let (out, into) = statements(plan, tenant);
        let rows = pipe(&mut source, &mut tx, &out, &into)
            .await
            .map_err(shard_err)?;
        first.get_or_insert(rows);
    }
    tx.commit().await.map_err(shard_err)?;
    dst.release();
    source.commit().await.map_err(shard_err)?;
    Ok(first.unwrap_or_default())
}

/// The source's `COPY … TO STDOUT` and the destination's `COPY … FROM STDIN` of `plan`.
fn statements(plan: &Plan, tenant: TenantId) -> (String, String) {
    let names = column_list(plan.columns.iter().map(|(name, _)| name.as_str()));
    let table = ident(plan.entry.table);
    let order = plan
        .entry
        .order_by()
        .map(|c| format!(" ORDER BY {}", ident(c)))
        .unwrap_or_default();
    // A `TenantId` prints as a UUID: hex digits and dashes only.
    let out = format!(
        "COPY (SELECT {names} FROM {table} WHERE {} = '{}'{order}) TO STDOUT (FORMAT binary)",
        ident(plan.entry.key()),
        tenant.as_uuid(),
    );
    let into = format!("COPY {table} ({names}) FROM STDIN (FORMAT binary)");
    (out, into)
}

/// Streams the source's `out` into the destination's `into`; returns the rows written.
async fn pipe(
    src: &mut PgConnection,
    dst: &mut PgConnection,
    out: &str,
    into: &str,
) -> Result<u64, sqlx::Error> {
    let mut sink = dst.copy_in_raw(into).await?;
    let mut rows = match src.copy_out_raw(out).await {
        Ok(rows) => rows,
        Err(err) => {
            let _ = sink.abort("the source refused the copy").await;
            return Err(err);
        }
    };
    while let Some(chunk) = rows.next().await {
        match chunk {
            Ok(bytes) => {
                sink.send(bytes).await?;
            }
            Err(err) => {
                let _ = sink.abort("the source failed during the copy").await;
                return Err(err);
            }
        }
    }
    sink.finish().await
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    #[test]
    fn statements_name_every_column_and_order_the_audit_log() {
        let tenant = TenantId::from_uuid(Uuid::from_u128(1));
        let plan = Plan {
            entry: manifest::entry_of("audit_log").unwrap(),
            columns: vec![
                ("tenant_id".into(), "uuid".into()),
                ("seq".into(), "bigint".into()),
            ],
        };
        let (out, into) = statements(&plan, tenant);
        assert_eq!(
            out,
            "COPY (SELECT \"tenant_id\", \"seq\" FROM \"audit_log\" WHERE \"tenant_id\" = \
             '00000000-0000-0000-0000-000000000001' ORDER BY \"seq\") TO STDOUT (FORMAT binary)"
        );
        assert_eq!(
            into,
            "COPY \"audit_log\" (\"tenant_id\", \"seq\") FROM STDIN (FORMAT binary)"
        );
    }

    /// The outbox streams in commit order and leaves `id` to the destination's identity.
    #[test]
    fn the_outbox_is_copied_in_id_order_without_its_id() {
        let tenant = TenantId::from_uuid(Uuid::from_u128(1));
        let plan = Plan {
            entry: manifest::entry_of("relationship_outbox").unwrap(),
            columns: vec![("tenant_id".into(), "uuid".into())],
        };
        let (out, into) = statements(&plan, tenant);
        assert!(
            out.ends_with("ORDER BY \"id\") TO STDOUT (FORMAT binary)"),
            "{out}"
        );
        assert_eq!(
            into,
            "COPY \"relationship_outbox\" (\"tenant_id\") FROM STDIN (FORMAT binary)"
        );
    }

    #[test]
    fn a_cycle_is_copied_as_one_group() {
        let drives = manifest::entry_of("drives").unwrap();
        let tables: Vec<&str> = group(drives).iter().map(|e| e.table).collect();
        assert_eq!(tables, ["drives", "nodes", "versions"]);
        assert_eq!(group(manifest::entry_of("blobs").unwrap()).len(), 1);
    }

    #[test]
    fn only_the_first_table_clears_every_table() {
        let first = manifest::entry_of("tenants").unwrap();
        let all = cleared(first);
        assert_eq!(all.len(), manifest::copied_tables().len());
        assert_eq!(
            all.last().map(|e| e.table),
            Some("tenants"),
            "children first"
        );
        let drives = manifest::entry_of("drives").unwrap();
        let tables: Vec<&str> = cleared(drives).iter().map(|e| e.table).collect();
        assert_eq!(tables, ["versions", "nodes", "drives"]);
    }
}
