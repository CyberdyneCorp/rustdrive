//! A tenant's rows of one table, summarized for the move's verification (decision T16
//! `verifying`): the row count and `rustdrive_move_checksum`'s order-independent digest
//! (migration 1120) over the copied columns, sorted by name so the digest does not depend on
//! a table's physical column order. Columns the destination sets on import (the manifest's
//! `checksum_skips`) are left out. Equal on both shards when the copy is complete and nobody
//! changed a row; a tampered, missing or extra row changes the table's digest or count.

use rustdrive_application::AppError;
use rustdrive_application::ports::tenant_mover::TableChecksum;
use rustdrive_domain::TenantId;
use sqlx::PgPool;

use super::manifest::Entry;
use super::shard_err;

pub(super) async fn checksum(
    pool: &PgPool,
    tenant: TenantId,
    entry: &Entry,
) -> Result<TableChecksum, AppError> {
    let mut conn = pool.acquire().await.map_err(shard_err)?;
    let mut names: Vec<String> = super::columns(&mut conn, entry.table)
        .await?
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| !entry.checksum_skips().contains(&name.as_str()))
        .collect();
    names.sort();
    let (rows, digest): (i64, String) = sqlx::query_as(
        "SELECT row_count, digest FROM rustdrive_move_checksum($1::regclass, $2, $3, $4)",
    )
    .bind(format!("public.{}", super::ident(entry.table)))
    .bind(entry.key())
    .bind(&names)
    .bind(tenant.as_uuid())
    .fetch_one(&mut *conn)
    .await
    .map_err(shard_err)?;
    Ok(TableChecksum {
        table: entry.table.to_owned(),
        rows: u64::try_from(rows).unwrap_or_default(),
        digest,
    })
}
