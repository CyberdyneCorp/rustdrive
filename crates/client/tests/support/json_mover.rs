//! A test-only [`TenantMover`] over real shard databases: each table's rows of the tenant are
//! read as JSON on the source and inserted with `jsonb_populate_recordset` on the destination,
//! in foreign-key order, verbatim: triggers are off (`session_replication_role = replica`, so
//! no refcount, residency or audit-enqueue trigger counts a copied row twice), and copied
//! events are marked `moved_in` as the import guard of 1104 would. It stands in for
//! W2-MOVE-COPY's binary-`COPY` `PgTenantMover` so the move tests can run a whole move between
//! two databases; it needs a superuser.
//!
//! Shared by `crates/client/tests/move_cursors.rs` and `crates/bin/rustdrive/tests/tenant_move.rs`
//! (included with `#[path]`).

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::tenant_mover::{
    CopiedRows, PurgeProgress, TableChecksum, TenantMover,
};
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::ShardId;
use serde_json::Value;
use sqlx::PgPool;

/// Shard tables a move does not copy (the manifest's `drain`, `skip` and `none` rules, T17).
const NOT_COPIED: [&str; 4] = [
    "audit_pending",
    "relationship_outbox",
    "blob_orphan_sightings",
    "tenant_residency",
];

/// Columns left out of checksums: the copy sets them (`events.moved_in`).
const NOT_CHECKSUMMED: [&str; 1] = ["moved_in"];

#[derive(Debug, Clone)]
pub struct JsonMover {
    shards: BTreeMap<ShardId, PgPool>,
    /// Copied tables in foreign-key order, with their writable columns.
    tables: Vec<(String, Vec<String>)>,
}

#[allow(clippy::needless_pass_by_value, reason = "used as map_err(err)")]
fn err(e: sqlx::Error) -> AppError {
    AppError::shard_unavailable().with_source(e.to_string())
}

impl JsonMover {
    /// The tables of `sample` (a migrated shard) that hold tenant rows, parents first.
    pub async fn new(shards: BTreeMap<ShardId, PgPool>, sample: &PgPool) -> Self {
        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT c.table_name::text FROM information_schema.columns c
             JOIN information_schema.tables t
               ON t.table_schema = c.table_schema AND t.table_name = c.table_name
             WHERE c.table_schema = 'public' AND t.table_type = 'BASE TABLE'
               AND c.column_name = 'tenant_id'
             ORDER BY 1",
        )
        .fetch_all(sample)
        .await
        .unwrap();
        let tables: BTreeSet<String> = tables
            .into_iter()
            .filter(|t| !NOT_COPIED.contains(&t.as_str()))
            .chain(["tenants".to_owned()])
            .collect();
        let edges: Vec<(String, String)> = sqlx::query_as(
            "SELECT conrelid::regclass::text, confrelid::regclass::text FROM pg_constraint
             WHERE contype = 'f' AND connamespace = 'public'::regnamespace",
        )
        .fetch_all(sample)
        .await
        .unwrap();
        let mut ordered = Vec::new();
        for table in topological(&tables, &edges) {
            let columns = writable_columns(sample, &table).await;
            ordered.push((table, columns));
        }
        Self {
            shards,
            tables: ordered,
        }
    }

    fn pool(&self, shard: &ShardId) -> &PgPool {
        &self.shards[shard]
    }

    fn columns(&self, table: &str) -> Result<&[String], AppError> {
        self.tables
            .iter()
            .find(|(t, _)| t == table)
            .map(|(_, c)| c.as_slice())
            .ok_or_else(|| AppError::invalid(format!("{table} is not copied")))
    }
}

/// Parents before children (Kahn's algorithm, ties by name).
fn topological(tables: &BTreeSet<String>, edges: &[(String, String)]) -> Vec<String> {
    let mut parents: BTreeMap<&str, BTreeSet<&str>> = tables
        .iter()
        .map(|t| (t.as_str(), BTreeSet::new()))
        .collect();
    for (child, parent) in edges {
        if child != parent
            && tables.contains(parent)
            && let Some(set) = parents.get_mut(child.as_str())
        {
            set.insert(parent.as_str());
        }
    }
    let mut ordered = Vec::new();
    while !parents.is_empty() {
        let mut ready: Vec<&str> = parents
            .iter()
            .filter(|(_, p)| p.is_empty())
            .map(|(t, _)| *t)
            .collect();
        if ready.is_empty() {
            // A cycle (nodes and versions, sites and snapshots): the copy runs with its
            // triggers, foreign keys included, off, so any member may go first.
            ready.extend(parents.keys().next().copied());
        }
        for table in ready {
            parents.remove(table);
            for set in parents.values_mut() {
                set.remove(table);
            }
            ordered.push(table.to_owned());
        }
    }
    ordered
}

async fn writable_columns(pool: &PgPool, table: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns
         WHERE table_schema = 'public' AND table_name = $1 AND is_generated = 'NEVER'
         ORDER BY ordinal_position",
    )
    .bind(table)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Column names as quoted identifiers (some are keywords: `offset`).
fn quoted<'a>(columns: impl Iterator<Item = &'a String>) -> String {
    columns
        .map(|c| format!("\"{c}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

fn key_column(table: &str) -> &'static str {
    if table == "tenants" {
        "id"
    } else {
        "tenant_id"
    }
}

#[async_trait]
impl TenantMover for JsonMover {
    fn tables(&self) -> Vec<String> {
        self.tables.iter().map(|(t, _)| t.clone()).collect()
    }

    async fn copy_table(
        &self,
        from: &ShardId,
        to: &ShardId,
        tenant: TenantId,
        table: &str,
    ) -> Result<CopiedRows, AppError> {
        let columns = quoted(self.columns(table)?.iter());
        let key = key_column(table);
        // Table and column names come from the catalog of a migrated shard.
        let read = format!(
            "SELECT coalesce(jsonb_agg(to_jsonb(t)), '[]') FROM {table} t WHERE {key} = $1"
        );
        let rows: Value = sqlx::query_scalar(sqlx::AssertSqlSafe(read))
            .bind(tenant.as_uuid())
            .fetch_one(self.pool(from))
            .await
            .map_err(err)?;
        let mut tx = self.pool(to).begin().await.map_err(err)?;
        sqlx::query("SET LOCAL session_replication_role = replica")
            .execute(&mut *tx)
            .await
            .map_err(err)?;
        let delete = format!("DELETE FROM {table} WHERE {key} = $1");
        sqlx::query(sqlx::AssertSqlSafe(delete))
            .bind(tenant.as_uuid())
            .execute(&mut *tx)
            .await
            .map_err(err)?;
        let insert = format!(
            "INSERT INTO {table} ({columns}) OVERRIDING SYSTEM VALUE
             SELECT {columns} FROM jsonb_populate_recordset(NULL::{table}, $1)"
        );
        let done = sqlx::query(sqlx::AssertSqlSafe(insert))
            .bind(&rows)
            .execute(&mut *tx)
            .await
            .map_err(err)?;
        if table == "events" {
            sqlx::query("UPDATE events SET moved_in = true WHERE tenant_id = $1")
                .bind(tenant.as_uuid())
                .execute(&mut *tx)
                .await
                .map_err(err)?;
        }
        tx.commit().await.map_err(err)?;
        Ok(CopiedRows(done.rows_affected()))
    }

    async fn checksum(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        table: &str,
    ) -> Result<TableChecksum, AppError> {
        let columns: Vec<&String> = self
            .columns(table)?
            .iter()
            .filter(|c| !NOT_CHECKSUMMED.contains(&c.as_str()))
            .collect();
        let row = quoted(columns.into_iter());
        let key = key_column(table);
        let sql = format!(
            "SELECT count(*), coalesce(md5(string_agg(h, '' ORDER BY h)), '')
             FROM (SELECT md5(ROW({row})::text) AS h FROM {table} WHERE {key} = $1) r"
        );
        let (rows, digest): (i64, String) = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(tenant.as_uuid())
            .fetch_one(self.pool(shard))
            .await
            .map_err(err)?;
        Ok(TableChecksum {
            table: table.to_owned(),
            rows: u64::try_from(rows).unwrap(),
            digest,
        })
    }

    async fn advance_sequences(&self, from: &ShardId, to: &ShardId) -> Result<(), AppError> {
        let sequences: Vec<Option<String>> = sqlx::query_scalar(
            "SELECT pg_get_serial_sequence(format('%I', table_name), column_name::text)
             FROM information_schema.columns
             WHERE table_schema = 'public'
               AND (is_identity = 'YES' OR column_default LIKE 'nextval(%')
             UNION SELECT 'public.events_seq_seq'",
        )
        .fetch_all(self.pool(from))
        .await
        .map_err(err)?;
        for sequence in sequences.into_iter().flatten() {
            let last = format!("SELECT last_value FROM {sequence}");
            let source: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(last.clone()))
                .fetch_one(self.pool(from))
                .await
                .map_err(err)?;
            sqlx::query(
                "SELECT setval($1::regclass, greatest($2, (SELECT last_value FROM pg_sequences
                     WHERE format('%I.%I', schemaname, sequencename)::regclass = $1::regclass)))",
            )
            .bind(&sequence)
            .bind(source)
            .execute(self.pool(to))
            .await
            .map_err(err)?;
        }
        Ok(())
    }

    /// Any shard, without the source retention: a test mover.
    async fn may_receive(&self, _shard: &ShardId, _tenant: TenantId) -> Result<bool, AppError> {
        Ok(true)
    }

    /// Every `departed` tenant of `shard`, without the source retention: a test mover.
    async fn departed(&self, shard: &ShardId) -> Result<Vec<TenantId>, AppError> {
        let tenants: Vec<uuid::Uuid> = sqlx::query_scalar(
            "SELECT tenant_id FROM tenant_residency WHERE state = 'departed' ORDER BY changed_at",
        )
        .fetch_all(self.pool(shard))
        .await
        .map_err(err)?;
        Ok(tenants.into_iter().map(TenantId::from_uuid).collect())
    }

    async fn purge_departed(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        _batch_rows: u32,
    ) -> Result<PurgeProgress, AppError> {
        let pool = self.pool(shard);
        let state: Option<String> =
            sqlx::query_scalar("SELECT state FROM tenant_residency WHERE tenant_id = $1")
                .bind(tenant.as_uuid())
                .fetch_optional(pool)
                .await
                .map_err(err)?;
        if state.as_deref() != Some("departed") {
            return Err(AppError::conflict("the tenant has not departed this shard"));
        }
        let mut tx = pool.begin().await.map_err(err)?;
        // The audit tables refuse deletes through their triggers (0100); a test superuser
        // skips them as the purge function of W2-MOVE-COPY does.
        sqlx::query("SET LOCAL session_replication_role = replica")
            .execute(&mut *tx)
            .await
            .map_err(err)?;
        let mut deleted = 0;
        for (table, _) in self.tables.iter().rev() {
            let delete = format!("DELETE FROM {table} WHERE {} = $1", key_column(table));
            let done = sqlx::query(sqlx::AssertSqlSafe(delete))
                .bind(tenant.as_uuid())
                .execute(&mut *tx)
                .await
                .map_err(err)?;
            deleted += done.rows_affected();
        }
        tx.commit().await.map_err(err)?;
        Ok(PurgeProgress {
            deleted,
            done: true,
        })
    }
}
