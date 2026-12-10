//! [`PgMoveVerifier`]: the reads of an online move's three verification passes (phase 9,
//! decision L15) over each shard's API pool.
//!
//! - Chunks walk a table's rows of the tenant in primary-key order. A key travels as the JSON
//!   object of its columns (`jsonb_build_object`) and is turned back into the table's types
//!   with `jsonb_populate_record(NULL::<table>, key)`, so a composite key of any column types
//!   compares as a row (`(a, b) > (…)`).
//! - Every digest uses the phase-8 checksum's row text (`ROW(columns)::text`, the copied
//!   columns sorted by name, the manifest's `checksum_skips` left out, migration 1120's text
//!   settings pinned with `SET LOCAL`) and its order-independent sum, so a chunk spanning a
//!   whole table has `rustdrive_move_checksum`'s count and digest.
//! - Snapshots for pass 3: [`MoveVerifier::export_snapshot`] opens a `REPEATABLE READ`
//!   transaction on a connection detached from the pool, exports its snapshot and keeps the
//!   connection in this process for at most `hold_for`, after which a timer drops it (closing
//!   the connection ends the transaction). [`MoveVerifier::snapshot_checksum`] imports the
//!   snapshot into a fresh transaction with `SET TRANSACTION SNAPSHOT` and runs
//!   `rustdrive_move_checksum` there; a snapshot this process does not hold (released,
//!   expired, exported by a process that stopped) is `None`.
//!
//! Identifiers come from the manifest and the catalog and are quoted; the tenant and keys are
//! bound parameters; a snapshot name (only ever one PostgreSQL returned) is checked to be
//! hexadecimal digits and dashes before it is written into `SET TRANSACTION SNAPSHOT`, which
//! takes no parameter.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::move_verifier::{Chunk, KeyRange, MoveVerifier, key_text};
use rustdrive_application::ports::tenant_mover::TableChecksum;
use rustdrive_application::ports::tenant_moves::MoveId;
use rustdrive_application::ports::tenant_replicator::Lsn;
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::ShardId;
use serde_json::Value;
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection, PgPool};

use super::manifest::{self, Entry};
use super::{column_list, ident, shard_err};

/// The text settings of `rustdrive_move_checksum` (migration 1120): two shards configured
/// differently still print a row the same way.
const PINNED_SETTINGS: &str = "SET LOCAL TimeZone = 'UTC'; SET LOCAL DateStyle = 'ISO, YMD'; \
     SET LOCAL IntervalStyle = 'postgres'; SET LOCAL extra_float_digits = 1; \
     SET LOCAL bytea_output = 'hex'";

/// The order-independent digest of the row hashes `rd_h` (hex SHA-256 of each row's text), as
/// `rustdrive_move_checksum` sums them.
const DIGEST: &str = "encode(sha256(convert_to(\
     coalesce(sum(('x' || substr(rd_h, 1, 16))::bit(64)::bigint::numeric), 0)::text || ':' || \
     coalesce(sum(('x' || substr(rd_h, 17, 16))::bit(64)::bigint::numeric), 0)::text, \
     'UTF8')), 'hex')";

/// A snapshot exported for pass 3 and the connection whose transaction holds it.
struct Held {
    shard: ShardId,
    name: String,
    generation: u64,
    _conn: PgConnection,
}

#[derive(Default)]
struct Snapshots {
    held: BTreeMap<MoveId, Held>,
    generation: u64,
}

/// The [`MoveVerifier`] over the shards' API pools.
pub struct PgMoveVerifier {
    shards: BTreeMap<ShardId, PgPool>,
    snapshots: Arc<Mutex<Snapshots>>,
}

impl fmt::Debug for PgMoveVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgMoveVerifier")
            .field("shards", &self.shards.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

fn locked(snapshots: &Mutex<Snapshots>) -> MutexGuard<'_, Snapshots> {
    snapshots.lock().unwrap_or_else(PoisonError::into_inner)
}

impl PgMoveVerifier {
    /// `shards`: each shard's API pool (`rustdrive_api`, as the mover's checksums use).
    pub fn new(shards: BTreeMap<ShardId, PgPool>) -> Self {
        Self {
            shards,
            snapshots: Arc::default(),
        }
    }

    fn pool(&self, id: &ShardId) -> Result<&PgPool, AppError> {
        self.shards
            .get(id)
            .ok_or_else(|| AppError::invalid(format!("shard {id} is not served by this verifier")))
    }

    /// A connection to `shard` in a read-only transaction with the pinned text settings.
    async fn reader(
        &self,
        shard: &ShardId,
    ) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, AppError> {
        let mut tx = self.pool(shard)?.begin().await.map_err(shard_err)?;
        tx.execute("SET TRANSACTION READ ONLY")
            .await
            .map_err(shard_err)?;
        pin_settings(&mut tx).await?;
        Ok(tx)
    }

    fn held_snapshot(&self, id: MoveId, shard: &ShardId) -> Option<String> {
        let snapshots = locked(&self.snapshots);
        let held = snapshots.held.get(&id)?;
        (held.shard == *shard).then(|| held.name.clone())
    }
}

async fn pin_settings(conn: &mut PgConnection) -> Result<(), AppError> {
    sqlx::raw_sql(PINNED_SETTINGS)
        .execute(conn)
        .await
        .map_err(shard_err)?;
    Ok(())
}

/// The manifest entry of a copied `table`; 400 `invalid` for any other.
fn copied(table: &str) -> Result<&'static Entry, AppError> {
    manifest::entry_of(table)
        .filter(|e| e.copied())
        .ok_or_else(|| AppError::invalid(format!("{table} is not copied by a tenant move")))
}

/// The columns a digest covers: the stored ones, sorted by name, without `checksum_skips`.
async fn digest_columns(conn: &mut PgConnection, entry: &Entry) -> Result<Vec<String>, AppError> {
    let mut names: Vec<String> = super::columns(conn, entry.table)
        .await?
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| !entry.checksum_skips().contains(&name.as_str()))
        .collect();
    names.sort();
    Ok(names)
}

/// The primary key's columns of `table`, in key order.
async fn key_columns(conn: &mut PgConnection, table: &str) -> Result<Vec<String>, AppError> {
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT a.attname::text
         FROM pg_index i
         CROSS JOIN LATERAL unnest(i.indkey) WITH ORDINALITY AS k (attnum, ord)
         JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum
         WHERE i.indrelid = to_regclass('public.' || quote_ident($1)) AND i.indisprimary
         ORDER BY k.ord",
    )
    .bind(table)
    .fetch_all(conn)
    .await
    .map_err(shard_err)?;
    if columns.is_empty() {
        return Err(AppError::internal(format!(
            "relation \"{table}\" does not exist or has no primary key"
        )));
    }
    Ok(columns)
}

/// What the chunk and row queries of one table are built from.
struct Shape {
    table: String,
    tenant_column: &'static str,
    keys: Vec<String>,
    columns: Vec<String>,
}

impl Shape {
    async fn of(conn: &mut PgConnection, entry: &Entry) -> Result<Self, AppError> {
        Ok(Self {
            table: format!("public.{}", ident(entry.table)),
            tenant_column: entry.key(),
            keys: key_columns(conn, entry.table).await?,
            columns: digest_columns(conn, entry).await?,
        })
    }

    /// `jsonb_build_object('<key>', <key>, …)`.
    fn key_object(&self) -> String {
        let pairs: Vec<String> = self
            .keys
            .iter()
            .map(|k| format!("'{}', {}", k.replace('\'', "''"), ident(k)))
            .collect();
        format!("jsonb_build_object({})", pairs.join(", "))
    }

    /// The key as a row: `(<key>, …)`.
    fn key_row(&self) -> String {
        format!("({})", column_list(self.keys.iter().map(String::as_str)))
    }

    /// The key of the JSON object bound as `param`, as a row of the table's types.
    fn key_of(&self, param: &str) -> String {
        format!(
            "(SELECT {} FROM jsonb_populate_record(NULL::{}, {param}))",
            column_list(self.keys.iter().map(String::as_str)),
            self.table
        )
    }

    /// `encode(sha256(ROW(<columns>)::text))`: one row's hash.
    fn row_hash(&self) -> String {
        format!(
            "encode(sha256(convert_to(ROW({})::text, 'UTF8')), 'hex')",
            column_list(self.columns.iter().map(String::as_str))
        )
    }

    /// The chunk query for `range`'s shape: `$1` tenant, then the bounds `range` has (JSON
    /// keys: `after`, then `through`), then the row limit (`NULL`: none). Only the bounds
    /// present are written, so the key comparisons stay index range conditions in any plan
    /// (no `$n IS NULL OR` branch a generic plan could not fold). The rows are limited in key
    /// order first, then aggregated; the last key is the greatest of the chunk.
    fn chunk_sql(&self, range: &KeyRange) -> String {
        let row = self.key_row();
        let mut conditions = vec![format!("{} = $1", ident(self.tenant_column))];
        let mut param = 1;
        for (bound, op) in [(&range.after, ">"), (&range.through, "<=")] {
            if bound.is_some() {
                param += 1;
                let key = self.key_of(&format!("${param}"));
                conditions.push(format!("{row} {op} {key}"));
            }
        }
        let order = column_list(self.keys.iter().map(String::as_str));
        let descending: Vec<String> = self
            .keys
            .iter()
            .map(|k| format!("{} DESC", ident(k)))
            .collect();
        format!(
            "SELECT count(*), {DIGEST}, (array_agg(rd_k ORDER BY {descending}))[1]
             FROM (SELECT {hash} AS rd_h, {object} AS rd_k, {order}
                   FROM {table}
                   WHERE {conditions}
                   ORDER BY {order}
                   LIMIT ${limit}) AS chunk",
            descending = descending.join(", "),
            hash = self.row_hash(),
            object = self.key_object(),
            table = self.table,
            conditions = conditions.join(" AND "),
            limit = param + 1,
        )
    }

    /// The rows query: `$1` tenant, `$2` a JSON array of keys.
    fn rows_sql(&self) -> String {
        format!(
            "SELECT {object}, {hash} FROM {table}
             WHERE {tenant} = $1
               AND {row} IN (SELECT {keys} FROM jsonb_populate_recordset(NULL::{table}, $2))",
            object = self.key_object(),
            hash = self.row_hash(),
            table = self.table,
            tenant = ident(self.tenant_column),
            row = self.key_row(),
            keys = column_list(self.keys.iter().map(String::as_str)),
        )
    }
}

/// A snapshot name as PostgreSQL prints it (`00000003-0000001B-1`).
fn valid_snapshot_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

#[async_trait]
impl MoveVerifier for PgMoveVerifier {
    async fn current_lsn(&self, shard: &ShardId) -> Result<Lsn, AppError> {
        let text: String = sqlx::query_scalar("SELECT pg_current_wal_lsn()::text")
            .fetch_one(self.pool(shard)?)
            .await
            .map_err(shard_err)?;
        Lsn::parse(&text).ok_or_else(|| AppError::internal(format!("unreadable LSN {text}")))
    }

    async fn chunk(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        table: &str,
        range: &KeyRange,
        limit: Option<u32>,
    ) -> Result<Chunk, AppError> {
        let entry = copied(table)?;
        let mut tx = self.reader(shard).await?;
        let shape = Shape::of(&mut tx, entry).await?;
        let mut query =
            sqlx::query_as(AssertSqlSafe(shape.chunk_sql(range))).bind(tenant.as_uuid());
        for bound in [&range.after, &range.through].into_iter().flatten() {
            query = query.bind(bound);
        }
        let (rows, digest, last): (i64, String, Option<Value>) = query
            .bind(limit.map(i64::from))
            .fetch_one(&mut *tx)
            .await
            .map_err(shard_err)?;
        tx.rollback().await.map_err(shard_err)?;
        Ok(Chunk {
            rows: u64::try_from(rows).unwrap_or_default(),
            digest,
            last,
        })
    }

    async fn row_digests(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        table: &str,
        keys: &[Value],
    ) -> Result<BTreeMap<String, String>, AppError> {
        let entry = copied(table)?;
        if keys.is_empty() {
            return Ok(BTreeMap::new());
        }
        let mut tx = self.reader(shard).await?;
        let shape = Shape::of(&mut tx, entry).await?;
        let rows: Vec<(Value, String)> = sqlx::query_as(AssertSqlSafe(shape.rows_sql()))
            .bind(tenant.as_uuid())
            .bind(Value::Array(keys.to_vec()))
            .fetch_all(&mut *tx)
            .await
            .map_err(shard_err)?;
        tx.rollback().await.map_err(shard_err)?;
        Ok(rows
            .into_iter()
            .map(|(key, digest)| (key_text(&key), digest))
            .collect())
    }

    async fn not_moved_in(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        after: Option<i64>,
        through: Option<i64>,
    ) -> Result<u64, AppError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events
             WHERE tenant_id = $1 AND NOT moved_in
               AND ($2::bigint IS NULL OR seq > $2) AND ($3::bigint IS NULL OR seq <= $3)",
        )
        .bind(tenant.as_uuid())
        .bind(after)
        .bind(through)
        .fetch_one(self.pool(shard)?)
        .await
        .map_err(shard_err)?;
        Ok(u64::try_from(count).unwrap_or_default())
    }

    async fn export_snapshot(
        &self,
        shard: &ShardId,
        id: MoveId,
        hold_for: Duration,
    ) -> Result<String, AppError> {
        let pool = self.pool(shard)?;
        let mut conn = pool.acquire().await.map_err(shard_err)?.detach();
        conn.execute("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await
            .map_err(shard_err)?;
        let name: String = sqlx::query_scalar("SELECT pg_export_snapshot()")
            .fetch_one(&mut conn)
            .await
            .map_err(shard_err)?;
        let generation = {
            let mut snapshots = locked(&self.snapshots);
            snapshots.generation += 1;
            let generation = snapshots.generation;
            let held = Held {
                shard: shard.clone(),
                name: name.clone(),
                generation,
                _conn: conn,
            };
            snapshots.held.insert(id, held);
            generation
        };
        // Bounded: the transaction ends when the timer drops its connection.
        let snapshots = Arc::clone(&self.snapshots);
        tokio::spawn(async move {
            tokio::time::sleep(hold_for).await;
            let mut snapshots = locked(&snapshots);
            if snapshots
                .held
                .get(&id)
                .is_some_and(|h| h.generation == generation)
            {
                snapshots.held.remove(&id);
            }
        });
        Ok(name)
    }

    async fn snapshot_checksum(
        &self,
        shard: &ShardId,
        id: MoveId,
        tenant: TenantId,
        table: &str,
    ) -> Result<Option<TableChecksum>, AppError> {
        let entry = copied(table)?;
        let Some(name) = self.held_snapshot(id, shard) else {
            return Ok(None);
        };
        if !valid_snapshot_name(&name) {
            return Err(AppError::internal(format!(
                "unexpected snapshot name {name}"
            )));
        }
        let mut conn = self.pool(shard)?.acquire().await.map_err(shard_err)?;
        let mut tx = conn.begin().await.map_err(shard_err)?;
        let import = format!(
            "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ; SET TRANSACTION READ ONLY; \
             SET TRANSACTION SNAPSHOT '{name}'"
        );
        if let Err(err) = sqlx::raw_sql(AssertSqlSafe(import)).execute(&mut *tx).await {
            // 22023: the exporting transaction ended meanwhile.
            let gone = err
                .as_database_error()
                .and_then(sqlx::error::DatabaseError::code)
                .is_some_and(|code| code == "22023");
            return if gone { Ok(None) } else { Err(shard_err(err)) };
        }
        let columns = digest_columns(&mut tx, entry).await?;
        let (rows, digest): (i64, String) = sqlx::query_as(
            "SELECT row_count, digest FROM rustdrive_move_checksum($1::regclass, $2, $3, $4)",
        )
        .bind(format!("public.{}", ident(entry.table)))
        .bind(entry.key())
        .bind(&columns)
        .bind(tenant.as_uuid())
        .fetch_one(&mut *tx)
        .await
        .map_err(shard_err)?;
        tx.rollback().await.map_err(shard_err)?;
        Ok(Some(TableChecksum {
            table: entry.table.to_owned(),
            rows: u64::try_from(rows).unwrap_or_default(),
            digest,
        }))
    }

    async fn release_snapshot(&self, id: MoveId) {
        let released = locked(&self.snapshots).held.remove(&id);
        drop(released);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_names_are_checked_before_use() {
        assert!(valid_snapshot_name("00000003-0000001B-1"));
        for bad in ["", "x'; DROP", "0000 0003", "00000003-0000001B-1'"] {
            assert!(!valid_snapshot_name(bad), "{bad}");
        }
    }

    #[test]
    fn chunk_queries_compare_composite_keys_as_rows() {
        let shape = Shape {
            table: "public.\"events\"".into(),
            tenant_column: "tenant_id",
            keys: vec!["tenant_id".into(), "seq".into()],
            columns: vec!["kind".into(), "seq".into()],
        };
        let all = shape.chunk_sql(&KeyRange::default());
        assert!(
            !all.contains("$2::jsonb") && all.contains("LIMIT $2"),
            "{all}"
        );
        let through = KeyRange {
            after: None,
            through: Some(serde_json::json!({"seq": 1})),
        };
        let sql = shape.chunk_sql(&through);
        assert!(sql.contains("(\"tenant_id\", \"seq\") <= (SELECT \"tenant_id\", \"seq\" FROM jsonb_populate_record(NULL::public.\"events\", $2))"), "{sql}");
        assert!(
            sql.contains("LIMIT $3") && !sql.contains("IS NULL"),
            "{sql}"
        );
        let both = KeyRange {
            after: Some(serde_json::json!({"seq": 0})),
            ..through
        };
        let sql = shape.chunk_sql(&both);
        assert!(sql.contains("(\"tenant_id\", \"seq\") > (SELECT \"tenant_id\", \"seq\" FROM jsonb_populate_record(NULL::public.\"events\", $2))"), "{sql}");
        assert!(
            sql.contains("<= (SELECT") && sql.contains("$3))") && sql.contains("LIMIT $4"),
            "{sql}"
        );
        assert!(
            sql.contains("jsonb_build_object('tenant_id', \"tenant_id\", 'seq', \"seq\")"),
            "{sql}"
        );
        assert!(sql.contains("ROW(\"kind\", \"seq\")::text"), "{sql}");
        assert!(shape.rows_sql().contains("jsonb_populate_recordset"));
    }
}
