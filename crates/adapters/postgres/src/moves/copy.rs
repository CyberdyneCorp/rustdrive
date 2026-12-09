//! Copying one table of a tenant from the source shard to the destination (decision T17).
//!
//! The source must hold the tenant `fenced` (nothing writes it) and the destination
//! `importing` (nothing reads it there); anything else is 409 `conflict`, so a copy can never
//! overwrite a tenant the destination serves. A copy first deletes what the destination holds
//! of the tenant in this table and every table copied after it (a resumed or repeated copy
//! starts clean, children first), then streams the rows with binary `COPY`:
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
//! chain order, so the link trigger re-checks each one as it arrives. A table tied to the
//! previous one by a deferred foreign key cycle (the manifest's `with` list) is copied in the
//! same transaction; copying it on its own reports what that copy wrote.

use futures::StreamExt;
use rustdrive_application::AppError;
use rustdrive_application::ports::tenant_mover::CopiedRows;
use rustdrive_domain::TenantId;
use sqlx::PgConnection;
use sqlx::pool::PoolConnection;
use sqlx::postgres::Postgres;

use super::manifest::{self, Entry, MANIFEST, Purge};
use super::{Column, MoverShard, column_list, ident, residency, shard_err};

/// A table's copy: its manifest entry and the columns both shards agree on.
struct Plan {
    entry: &'static Entry,
    columns: Vec<Column>,
}

pub(super) async fn copy_table(
    from: &MoverShard,
    to: &MoverShard,
    tenant: TenantId,
    entry: &'static Entry,
) -> Result<CopiedRows, AppError> {
    let mut dst = to.api.acquire().await.map_err(shard_err)?;
    if manifest::copied_with(entry.table).is_some() {
        return count(&mut dst, tenant, entry).await.map(CopiedRows);
    }
    let mut src = from.api.acquire().await.map_err(shard_err)?;
    require(&mut src, tenant, "fenced", "source").await?;
    require(&mut dst, tenant, "importing", "destination").await?;
    let mut plans = Vec::new();
    for member in group(entry) {
        plans.push(plan(&mut src, &mut dst, member).await?);
    }
    clear(&mut dst, tenant, entry).await?;
    drop(dst);
    let copied = stream(&mut src, to, tenant, &plans).await;
    if copied.is_err() {
        // A broken pipe can leave the source connection inside its COPY.
        src.close_on_drop();
    }
    copied.map(CopiedRows)
}

/// `entry` and the tables its copy writes with it.
fn group(entry: &'static Entry) -> Vec<&'static Entry> {
    let members = entry.with.iter().filter_map(|t| manifest::entry_of(t));
    std::iter::once(entry).chain(members).collect()
}

/// 409 `conflict` unless `tenant`'s residency on the shard `conn` reaches is `state`.
async fn require(
    conn: &mut PgConnection,
    tenant: TenantId,
    state: &str,
    side: &str,
) -> Result<(), AppError> {
    let found = residency(conn, tenant).await?;
    if found.as_deref() == Some(state) {
        return Ok(());
    }
    Err(AppError::conflict(format!(
        "the tenant is {} on the {side} shard; a copy needs it {state}",
        found.as_deref().unwrap_or("absent")
    )))
}

/// The columns of `entry` on the source, refused (409) unless the destination has the same.
async fn plan(
    src: &mut PgConnection,
    dst: &mut PgConnection,
    entry: &'static Entry,
) -> Result<Plan, AppError> {
    let columns = super::columns(src, entry.table).await?;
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

/// Deletes what the destination holds of `tenant` in `from`'s table and every copied table
/// after it, the last one first, in one transaction.
async fn clear(
    conn: &mut PoolConnection<Postgres>,
    tenant: TenantId,
    from: &Entry,
) -> Result<(), AppError> {
    let start = MANIFEST.iter().position(|e| e == from).unwrap_or(0);
    let mut tx = sqlx::Connection::begin(&mut **conn)
        .await
        .map_err(shard_err)?;
    for entry in MANIFEST[start..].iter().rev().filter(|e| e.copied()) {
        if entry.purge == Purge::Audit {
            clear_audit(&mut tx, tenant).await?;
            continue;
        }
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
/// audit tables refuse every other `DELETE`).
async fn clear_audit(conn: &mut PgConnection, tenant: TenantId) -> Result<(), AppError> {
    loop {
        let deleted: i64 =
            sqlx::query_scalar("SELECT rustdrive_purge_departed_audit($1, interval '0', 100000)")
                .bind(tenant.as_uuid())
                .fetch_one(&mut *conn)
                .await
                .map_err(shard_err)?;
        if deleted == 0 {
            return Ok(());
        }
    }
}

/// Copies every planned table in one destination transaction; returns the rows of the first.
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
    let mut tx = pool.begin().await.map_err(shard_err)?;
    sqlx::query("SELECT set_config('rustdrive.tenant_import', 'on', true)")
        .execute(&mut *tx)
        .await
        .map_err(shard_err)?;
    let mut first = None;
    for plan in plans {
        let (out, into) = statements(plan, tenant);
        let rows = pipe(src, &mut tx, &out, &into).await.map_err(shard_err)?;
        first.get_or_insert(rows);
    }
    tx.commit().await.map_err(shard_err)?;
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

    #[test]
    fn a_cycle_is_copied_as_one_group() {
        let drives = manifest::entry_of("drives").unwrap();
        let tables: Vec<&str> = group(drives).iter().map(|e| e.table).collect();
        assert_eq!(tables, ["drives", "nodes", "versions"]);
        assert_eq!(group(manifest::entry_of("blobs").unwrap()).len(), 1);
    }
}
