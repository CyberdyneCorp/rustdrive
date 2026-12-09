//! Advancing the destination's sequences past every copied value (decision T9).
//!
//! Every column of a copied table that draws from a sequence (`events.seq`, the
//! `credit_ledger` identity) is advanced on the destination to at least the source's last
//! value, through `rustdrive_advance_sequence` (migration 1120), which never moves a sequence
//! backwards. Every copied value was drawn from the source's sequence, so the moved tenant's
//! next number on the destination exceeds each of them. Other tenants of the destination only
//! see a gap in the numbers.

use rustdrive_application::AppError;
use sqlx::PgPool;

use super::{ident, manifest, shard_err};

/// A column backed by a sequence, and the sequence's last value on the source.
#[derive(Debug, sqlx::FromRow)]
struct Drawn {
    table: String,
    column: String,
    last: i64,
}

pub(super) async fn advance(from: &PgPool, to: &PgPool) -> Result<(), AppError> {
    let tables: Vec<String> = manifest::MANIFEST
        .iter()
        .filter(|e| e.copied())
        .map(|e| format!("public.{}", ident(e.table)))
        .collect();
    let drawn: Vec<Drawn> = sqlx::query_as(
        "SELECT c.relname::text AS table, a.attname::text AS column,
                coalesce(pg_sequence_last_value(
                    pg_get_serial_sequence(c.oid::regclass::text, a.attname)::regclass), 0) AS last
         FROM pg_class c
         JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
         WHERE c.oid = ANY (SELECT to_regclass(t) FROM unnest($1::text[]) AS t)
           AND pg_get_serial_sequence(c.oid::regclass::text, a.attname) IS NOT NULL
         ORDER BY 1, 2",
    )
    .bind(&tables)
    .fetch_all(from)
    .await
    .map_err(shard_err)?;
    for column in drawn {
        sqlx::query("SELECT rustdrive_advance_sequence($1::regclass, $2, $3)")
            .bind(format!("public.{}", ident(&column.table)))
            .bind(&column.column)
            .bind(column.last)
            .execute(to)
            .await
            .map_err(shard_err)?;
    }
    Ok(())
}
