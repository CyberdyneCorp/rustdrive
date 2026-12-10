//! Routing keys of tenant-less entry points (decision T7): share-link and file-request token
//! hashes, access key IDs and site slugs. The catalog is their uniqueness authority across
//! shards; the shard still re-checks every key it is handed.

use rustdrive_application::AppError;
use rustdrive_application::ports::tenant_directory::{Reservation, check_route_key, route_taken};
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::RoutingKeyKind;
use sqlx::PgPool;
use uuid::Uuid;

use crate::error::db_err;

pub(super) async fn route(
    pool: &PgPool,
    kind: RoutingKeyKind,
    key: &str,
) -> Result<Option<TenantId>, AppError> {
    let tenant: Option<Uuid> =
        sqlx::query_scalar("SELECT tenant_id FROM routing_keys WHERE kind = $1 AND key = $2")
            .bind(kind.as_str())
            .bind(key)
            .fetch_optional(pool)
            .await
            .map_err(db_err)?;
    Ok(tenant.map(TenantId::from_uuid))
}

pub(super) async fn reserve(
    pool: &PgPool,
    kind: RoutingKeyKind,
    key: &str,
    tenant: TenantId,
) -> Result<Reservation, AppError> {
    check_route_key(kind, key)?;
    // On a conflict the update locks and returns the row another reservation already holds,
    // so the answer names the holder even under concurrent reservations of one key. The
    // holder's own claim restarts the route's age (the reconciliation's grace period then
    // covers the commit in flight); `xmax = 0` only on the row this statement inserted.
    let (holder, inserted): (Uuid, bool) = sqlx::query_as(
        "INSERT INTO routing_keys (kind, key, tenant_id) VALUES ($1, $2, $3)
         ON CONFLICT (kind, key) DO UPDATE SET created_at = CASE
             WHEN routing_keys.tenant_id = EXCLUDED.tenant_id THEN now()
             ELSE routing_keys.created_at END
         RETURNING tenant_id, (xmax = 0) AS inserted",
    )
    .bind(kind.as_str())
    .bind(key)
    .bind(tenant.as_uuid())
    .fetch_one(pool)
    .await
    .map_err(refused)?;
    match (holder == tenant.as_uuid(), inserted) {
        (false, _) => Err(route_taken(kind)),
        (true, true) => Ok(Reservation::Fresh),
        (true, false) => Ok(Reservation::AlreadyHeld),
    }
}

pub(super) async fn release(
    pool: &PgPool,
    kind: RoutingKeyKind,
    key: &str,
    tenant: TenantId,
) -> Result<(), AppError> {
    sqlx::query("DELETE FROM routing_keys WHERE kind = $1 AND key = $2 AND tenant_id = $3")
        .bind(kind.as_str())
        .bind(key)
        .bind(tenant.as_uuid())
        .execute(pool)
        .await
        .map_err(db_err)?;
    Ok(())
}

/// A reservation for a tenant the catalog does not know is the caller's mistake.
fn refused(err: sqlx::Error) -> AppError {
    let foreign_key =
        matches!(&err, sqlx::Error::Database(db) if db.code().as_deref() == Some("23503"));
    if foreign_key {
        AppError::invalid("the tenant has no placement")
    } else {
        db_err(err)
    }
}
