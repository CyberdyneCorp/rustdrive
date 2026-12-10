//! Advancing the destination's sequences past every copied value (decision T9).
//!
//! The copied columns that draw from a sequence, [`ADVANCED`] (`events.seq`, the
//! `credit_ledger` identity), are advanced on the destination to at least the source's last
//! value, through `rustdrive_advance_sequence` (migration 1120), which never moves a sequence
//! backwards and serves these two columns only. Every copied value was drawn from the source's
//! sequence, so the moved tenant's next number on the destination exceeds each of them. Other
//! tenants of the destination only see a gap in the numbers. [`super::manifest::check`] reports
//! a copied column that draws from a sequence and is missing here.

use rustdrive_application::AppError;
use sqlx::PgPool;

use super::shard_err;

/// The `(table, column)` pairs a move advances, the only ones the database function accepts.
pub(super) const ADVANCED: &[(&str, &str)] = &[("credit_ledger", "id"), ("events", "seq")];

pub(super) async fn advance(from: &PgPool, to: &PgPool) -> Result<(), AppError> {
    for (table, column) in ADVANCED {
        let regclass = format!("public.{table}");
        let last: i64 = sqlx::query_scalar(
            "SELECT coalesce(pg_sequence_last_value(
                 pg_get_serial_sequence($1, $2)::regclass), 0)",
        )
        .bind(&regclass)
        .bind(column)
        .fetch_one(from)
        .await
        .map_err(shard_err)?;
        sqlx::query("SELECT rustdrive_advance_sequence($1::regclass, $2, $3)")
            .bind(&regclass)
            .bind(column)
            .bind(last)
            .execute(to)
            .await
            .map_err(shard_err)?;
    }
    Ok(())
}
