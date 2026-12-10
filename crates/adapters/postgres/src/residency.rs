//! The tenant gate for shard-bound writers (phase 8, decision T5).
//!
//! A cross-tenant query (a job claim, a singleton's sweep, the audit writer, the webhook
//! dispatcher, the outbox relay) reads only rows of tenants this shard holds:
//!
//! ```sql
//! tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
//! ```
//!
//! (`state IN ('active', 'fenced')` for the drain tasks: the audit writer, the webhook
//! dispatcher and the outbox relay), and a query that writes also calls
//! `rustdrive_gate_tenant(tenant_id, allow_fenced)` (migration 1106) on the rows it picked, in
//! the transaction that writes. The gate takes the tenant's gate lock in shared mode until the
//! transaction ends, so a move's fence waits for the writer, and it re-reads the residency after
//! a fence it waited for, so a row picked just before the fence is left alone. A query with a
//! `LIMIT` gates the picked rows in an outer query, which the planner cannot push below the
//! limit: the gate runs once per picked row, never once per scanned row.
//!
//! [`gate_tenant`] is the same check for a writer that names one tenant and must fail rather
//! than skip: the audit writer's append and checkpoint, and blob GC's object-key lock (an object
//! is deleted only by the shard where its tenant is `active`).

use rustdrive_application::AppError;
use rustdrive_domain::TenantId;
use sqlx::PgConnection;

use crate::error::db_err;

/// Whether the tenant gate lets the caller's transaction write `tenant`'s rows (the shared
/// gate lock is then held until it ends): `Tx::gate_tenant`, for a singleton's per-item write
/// transaction.
pub(crate) async fn passes(
    conn: &mut PgConnection,
    tenant: TenantId,
    allow_fenced: bool,
) -> Result<bool, AppError> {
    sqlx::query_scalar!(
        r#"SELECT rustdrive_gate_tenant($1, $2) AS "allowed!""#,
        tenant.as_uuid(),
        allow_fenced,
    )
    .fetch_one(&mut *conn)
    .await
    .map_err(db_err)
}

/// Passes the tenant gate in the caller's transaction (the shared gate lock is held until it
/// ends), or refuses: `tenant_moving` while the tenant is `fenced` (and not `allow_fenced`),
/// `tenant_not_here` when this shard does not hold it.
pub(crate) async fn gate_tenant(
    conn: &mut PgConnection,
    tenant: TenantId,
    allow_fenced: bool,
) -> Result<(), AppError> {
    if passes(conn, tenant, allow_fenced).await? {
        return Ok(());
    }
    // A fresh statement, so a fence the gate waited for is visible.
    let state = sqlx::query_scalar!(
        "SELECT state FROM tenant_residency WHERE tenant_id = $1",
        tenant.as_uuid(),
    )
    .fetch_optional(&mut *conn)
    .await
    .map_err(db_err)?;
    Err(refusal(state.as_deref()))
}

/// The error of a refused gate, by the tenant's residency state.
fn refusal(state: Option<&str>) -> AppError {
    match state {
        Some("fenced" | "active") => AppError::tenant_moving(),
        _ => AppError::tenant_not_here(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_application::ErrorCode;

    #[test]
    fn a_fenced_tenant_is_moving_and_any_other_refusal_is_not_here() {
        // `active` after a refusal: the gate waited for a fence that was then aborted.
        for state in [Some("fenced"), Some("active")] {
            assert_eq!(refusal(state).code(), ErrorCode::TenantMoving, "{state:?}");
        }
        for state in [Some("importing"), Some("departed"), None] {
            assert_eq!(refusal(state).code(), ErrorCode::TenantNotHere, "{state:?}");
        }
    }
}
