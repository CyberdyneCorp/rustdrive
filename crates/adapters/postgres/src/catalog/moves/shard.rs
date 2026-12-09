//! [`PgShardMoveControl`]: a move's statements on the shards (T5, T16) over the shards' pools.
//!
//! Residency transitions are single conditional statements on `tenant_residency` (1105), so a
//! repeated call finds the row already where it should be and changes nothing. The fence
//! takes the gate lock of 1106 exclusively inside its transaction (`pg_advisory_xact_lock`),
//! under a transaction-local `lock_timeout`: it waits for the tenant's in-flight gated
//! transactions, which hold the lock shared, flips the row and releases at commit.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::audit_log::ChainHead;
use rustdrive_application::ports::shard_move_control::{DrainStatus, MovedFacts, ShardMoveControl};
use rustdrive_domain::shard::{PlacementEpoch, Residency, ShardId};
use rustdrive_domain::{EventKind, TenantId};
use serde_json::json;
use sqlx::PgPool;

use crate::Database;
use crate::error::db_err;

/// The gate lock's advisory namespace (1106).
const GATE_LOCK: i32 = 0x5244_0005;

/// The move's statements on every shard it knows.
#[derive(Debug, Clone)]
pub struct PgShardMoveControl {
    shards: BTreeMap<ShardId, PgPool>,
}

impl PgShardMoveControl {
    pub fn new(shards: impl IntoIterator<Item = (ShardId, Database)>) -> Self {
        Self {
            shards: shards
                .into_iter()
                .map(|(id, db)| (id, db.pool().clone()))
                .collect(),
        }
    }

    /// The pool of `shard`; 503 `shard_unavailable` for a shard this node has no connection to.
    fn pool(&self, shard: &ShardId) -> Result<&PgPool, AppError> {
        self.shards.get(shard).ok_or_else(|| {
            AppError::shard_unavailable()
                .with_source(format!("no connection to shard {shard} is configured"))
        })
    }
}

/// A shard that cannot be reached is `shard_unavailable`; other errors stay as they are.
fn shard_err(err: sqlx::Error) -> AppError {
    let mapped = db_err(err);
    if mapped.code().is_unavailable() {
        AppError::shard_unavailable().with_source(mapped.detail().to_owned())
    } else {
        mapped
    }
}

fn not_allowed(
    what: &str,
    shard: &ShardId,
    found: Option<(Residency, PlacementEpoch)>,
) -> AppError {
    let found = found.map_or_else(
        || "no residency".to_owned(),
        |(state, epoch)| format!("{state} at epoch {}", epoch.0),
    );
    AppError::conflict(format!(
        "cannot {what} on shard {shard}: the tenant is {found} there"
    ))
}

fn is_lock_timeout(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db) if db.code().as_deref() == Some("55P03"))
}

/// Milliseconds for `lock_timeout`, at least 1 (0 would mean "wait forever").
fn timeout_ms(timeout: Duration) -> String {
    timeout.as_millis().max(1).to_string()
}

async fn residency_on(
    pool: &PgPool,
    tenant: TenantId,
) -> Result<Option<(Residency, PlacementEpoch)>, AppError> {
    let row: Option<(String, i64)> =
        sqlx::query_as("SELECT state, epoch FROM tenant_residency WHERE tenant_id = $1")
            .bind(tenant.as_uuid())
            .fetch_optional(pool)
            .await
            .map_err(shard_err)?;
    row.map(|(state, epoch)| {
        let state = Residency::parse(&state)
            .ok_or_else(|| AppError::internal(format!("unknown residency {state:?}")))?;
        Ok((state, PlacementEpoch(epoch)))
    })
    .transpose()
}

/// Moves `tenant`'s residency on `pool` to `to` when it is in one of `from` (and at `epoch`
/// when given). Whether a row changed.
async fn transition(
    pool: &PgPool,
    tenant: TenantId,
    from: &[Residency],
    to: Residency,
    epoch: Option<PlacementEpoch>,
) -> Result<bool, AppError> {
    let from: Vec<&str> = from.iter().map(|r| r.as_str()).collect();
    let done = sqlx::query(
        "UPDATE tenant_residency SET state = $3, changed_at = now()
         WHERE tenant_id = $1 AND state = ANY($2) AND ($4::bigint IS NULL OR epoch = $4)",
    )
    .bind(tenant.as_uuid())
    .bind(&from)
    .bind(to.as_str())
    .bind(epoch.map(|e| e.0))
    .execute(pool)
    .await
    .map_err(shard_err)?;
    Ok(done.rows_affected() == 1)
}

#[async_trait]
impl ShardMoveControl for PgShardMoveControl {
    async fn migrations(&self, shard: &ShardId) -> Result<BTreeSet<i64>, AppError> {
        let versions: Vec<i64> =
            sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success")
                .fetch_all(self.pool(shard)?)
                .await
                .map_err(shard_err)?;
        Ok(versions.into_iter().collect())
    }

    async fn residency(
        &self,
        shard: &ShardId,
        tenant: TenantId,
    ) -> Result<Option<(Residency, PlacementEpoch)>, AppError> {
        residency_on(self.pool(shard)?, tenant).await
    }

    async fn begin_import(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        epoch: PlacementEpoch,
    ) -> Result<(), AppError> {
        let pool = self.pool(shard)?;
        let set: Option<i64> = sqlx::query_scalar(
            "INSERT INTO tenant_residency (tenant_id, state, epoch) VALUES ($1, 'importing', $2)
             ON CONFLICT (tenant_id) DO UPDATE
             SET state = 'importing', epoch = $2, changed_at = now()
             WHERE tenant_residency.state IN ('importing', 'departed')
             RETURNING epoch",
        )
        .bind(tenant.as_uuid())
        .bind(epoch.0)
        .fetch_optional(pool)
        .await
        .map_err(shard_err)?;
        match set {
            Some(_) => Ok(()),
            None => Err(not_allowed(
                "import the tenant",
                shard,
                residency_on(pool, tenant).await?,
            )),
        }
    }

    async fn fence(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        lock_timeout: Duration,
    ) -> Result<bool, AppError> {
        let pool = self.pool(shard)?;
        let mut tx = pool.begin().await.map_err(shard_err)?;
        sqlx::query("SELECT set_config('lock_timeout', $1, true)")
            .bind(timeout_ms(lock_timeout))
            .execute(&mut *tx)
            .await
            .map_err(shard_err)?;
        let locked = sqlx::query("SELECT pg_advisory_xact_lock($1, rustdrive_tenant_lock_key($2))")
            .bind(GATE_LOCK)
            .bind(tenant.as_uuid())
            .execute(&mut *tx)
            .await;
        match locked {
            Err(err) if is_lock_timeout(&err) => return Ok(false),
            other => other.map_err(shard_err)?,
        };
        let fenced: Option<String> = sqlx::query_scalar(
            "UPDATE tenant_residency SET state = 'fenced', changed_at = now()
             WHERE tenant_id = $1 AND state IN ('active', 'fenced')
             RETURNING state",
        )
        .bind(tenant.as_uuid())
        .fetch_optional(&mut *tx)
        .await
        .map_err(shard_err)?;
        tx.commit().await.map_err(shard_err)?;
        match fenced {
            Some(_) => Ok(true),
            None => Err(not_allowed(
                "fence the tenant",
                shard,
                residency_on(pool, tenant).await?,
            )),
        }
    }

    async fn unfence(&self, shard: &ShardId, tenant: TenantId) -> Result<(), AppError> {
        let pool = self.pool(shard)?;
        transition(pool, tenant, &[Residency::Fenced], Residency::Active, None).await?;
        Ok(())
    }

    async fn drain_status(
        &self,
        shard: &ShardId,
        tenant: TenantId,
    ) -> Result<DrainStatus, AppError> {
        // Unchained: audited events with no chain entry yet (the API role may not read
        // `audit_pending`, 0101). Undispatched: only for a tenant with an active
        // subscription, the events after the dispatcher's position (a dispatcher that never
        // ran counts every event: it starts at the watermark and would skip them).
        let (running_jobs, unchained, outbox, undispatched): (i64, i64, i64, i64) = sqlx::query_as(
            "SELECT
                   (SELECT count(*) FROM jobs WHERE tenant_id = $1 AND state = 'running'),
                   (SELECT count(*) FROM events e
                    WHERE e.tenant_id = $1 AND e.audited AND NOT e.moved_in
                      AND NOT EXISTS (SELECT 1 FROM audit_log a
                                      WHERE a.tenant_id = e.tenant_id AND a.event_seq = e.seq)),
                   (SELECT count(*) FROM relationship_outbox
                    WHERE tenant_id = $1 AND state = 'pending'),
                   (SELECT count(*) FROM events e
                    WHERE e.tenant_id = $1 AND NOT e.moved_in
                      AND e.seq > coalesce(
                          (SELECT after_seq FROM webhook_dispatch_state WHERE singleton), -1)
                      AND EXISTS (SELECT 1 FROM webhook_subscriptions w
                                  WHERE w.tenant_id = $1 AND w.status = 'active'))",
        )
        .bind(tenant.as_uuid())
        .fetch_one(self.pool(shard)?)
        .await
        .map_err(shard_err)?;
        let count = |n: i64| u64::try_from(n).unwrap_or_default();
        Ok(DrainStatus {
            running_jobs: count(running_jobs),
            unchained_events: count(unchained),
            pending_outbox: count(outbox),
            undispatched_events: count(undispatched),
        })
    }

    async fn row_count(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        tables: &[String],
    ) -> Result<u64, AppError> {
        let pool = self.pool(shard)?;
        let mut rows = 0_u64;
        for table in tables {
            rows = rows.saturating_add(table_rows(pool, tenant, table).await?);
        }
        Ok(rows)
    }

    async fn audit_head(
        &self,
        shard: &ShardId,
        tenant: TenantId,
    ) -> Result<Option<ChainHead>, AppError> {
        let head: Option<(i64, Vec<u8>)> = sqlx::query_as(
            "SELECT seq, entry_hash FROM audit_log WHERE tenant_id = $1
             ORDER BY seq DESC LIMIT 1",
        )
        .bind(tenant.as_uuid())
        .fetch_optional(self.pool(shard)?)
        .await
        .map_err(shard_err)?;
        Ok(head.map(|(seq, hash)| ChainHead { seq, hash }))
    }

    async fn activate(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        facts: &MovedFacts,
    ) -> Result<(), AppError> {
        let pool = self.pool(shard)?;
        let mut tx = pool.begin().await.map_err(shard_err)?;
        let activated = sqlx::query(
            "UPDATE tenant_residency SET state = 'active', changed_at = now()
             WHERE tenant_id = $1 AND state = 'importing' AND epoch = $2",
        )
        .bind(tenant.as_uuid())
        .bind(facts.epoch.0)
        .execute(&mut *tx)
        .await
        .map_err(shard_err)?;
        if activated.rows_affected() == 1 {
            // Appended last, as every event is; audited, so the destination's audit writer
            // chains it after every copied entry.
            let payload = json!({
                "from": facts.from.as_str(),
                "to": facts.to.as_str(),
                "epoch": facts.epoch.0,
            });
            sqlx::query(
                "INSERT INTO events (tenant_id, kind, payload, audited) VALUES ($1, $2, $3, true)",
            )
            .bind(tenant.as_uuid())
            .bind(EventKind::TenantMoved.as_str())
            .bind(payload)
            .execute(&mut *tx)
            .await
            .map_err(shard_err)?;
            return tx.commit().await.map_err(shard_err);
        }
        drop(tx);
        match residency_on(pool, tenant).await? {
            Some((Residency::Active, epoch)) if epoch == facts.epoch => Ok(()),
            found => Err(not_allowed("activate the tenant", shard, found)),
        }
    }

    async fn depart(&self, shard: &ShardId, tenant: TenantId) -> Result<(), AppError> {
        let pool = self.pool(shard)?;
        if transition(
            pool,
            tenant,
            &[Residency::Fenced],
            Residency::Departed,
            None,
        )
        .await?
        {
            return Ok(());
        }
        match residency_on(pool, tenant).await? {
            Some((Residency::Departed, _)) => Ok(()),
            found => Err(not_allowed("depart the tenant", shard, found)),
        }
    }

    async fn discard_import(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        epoch: PlacementEpoch,
    ) -> Result<bool, AppError> {
        let pool = self.pool(shard)?;
        let importing = [Residency::Importing];
        if transition(pool, tenant, &importing, Residency::Departed, Some(epoch)).await? {
            return Ok(true);
        }
        let found = residency_on(pool, tenant).await?;
        Ok(found == Some((Residency::Departed, epoch)))
    }
}

/// `tenant`'s rows in `table`: `tenants` holds the tenant itself, every other shard table keys
/// on `tenant_id`. `table` comes from the mover's manifest and must be a plain identifier.
async fn table_rows(pool: &PgPool, tenant: TenantId, table: &str) -> Result<u64, AppError> {
    let plain = table
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if !plain || table.is_empty() {
        return Err(AppError::invalid(format!("{table:?} is not a table name")));
    }
    let column = if table == "tenants" {
        "id"
    } else {
        "tenant_id"
    };
    // `table` and `column` are checked identifiers, so interpolating them is safe.
    let sql = format!("SELECT count(*) FROM {table} WHERE {column} = $1");
    let rows: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(tenant.as_uuid())
        .fetch_one(pool)
        .await
        .map_err(shard_err)?;
    Ok(u64::try_from(rows).unwrap_or_default())
}
