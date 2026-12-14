//! The counter-invariant sweep (quotas task 2.9): `tenant_usage` and `user_usage` equal the
//! sums they count, recomputed from `versions` (stored bytes, per `created_by`) and from the
//! open upload sessions (reserved bytes, `active` or `committing`).
//!
//! The test databases of the use-case suites (`tree.rs` with the safe-save merge,
//! `file_requests.rs`, `s3_multipart.rs`, `tenant_uow.rs` with simple uploads,
//! `quarantine.rs`) run it when they are dropped, so every scenario ends with it: a use case
//! that writes or deletes versions without going through `content::reference_version` or
//! `content::release_versions` fails the scenario that exercises it. Suites driving the
//! repositories directly (`uploads.rs`, `versions.rs`) bypass the accounting by design and do
//! not sweep.
#![allow(dead_code, reason = "each test binary uses a part of this module")]

use sqlx::Connection;

/// Each counter that differs from its recomputed sum, as `scope tenant subject: counted
/// (logical, reserved) != computed (logical, reserved)`.
const DRIFT: &str = "
WITH v AS (
    SELECT tenant_id, created_by AS subject_id, sum(size)::bigint AS logical
    FROM versions GROUP BY 1, 2
), u AS (
    SELECT tenant_id, created_by AS subject_id, sum(length)::bigint AS reserved
    FROM uploads WHERE state IN ('active', 'committing') GROUP BY 1, 2
), per_user AS (
    SELECT tenant_id, subject_id, COALESCE(v.logical, 0) AS logical,
           COALESCE(u.reserved, 0) AS reserved
    FROM v FULL JOIN u USING (tenant_id, subject_id)
), per_tenant AS (
    SELECT tenant_id, sum(logical)::bigint AS logical, sum(reserved)::bigint AS reserved
    FROM per_user GROUP BY 1
)
SELECT format('user %s %s: counted (%s, %s) != computed (%s, %s)', tenant_id, subject_id,
              COALESCE(c.logical_bytes, 0), COALESCE(c.reserved_bytes, 0),
              COALESCE(s.logical, 0), COALESCE(s.reserved, 0))
FROM per_user s FULL JOIN user_usage c USING (tenant_id, subject_id)
WHERE COALESCE(c.logical_bytes, 0) <> COALESCE(s.logical, 0)
   OR COALESCE(c.reserved_bytes, 0) <> COALESCE(s.reserved, 0)
UNION ALL
SELECT format('tenant %s: counted (%s, %s) != computed (%s, %s)', tenant_id,
              COALESCE(c.logical_bytes, 0), COALESCE(c.reserved_bytes, 0),
              COALESCE(s.logical, 0), COALESCE(s.reserved, 0))
FROM per_tenant s FULL JOIN tenant_usage c USING (tenant_id)
WHERE COALESCE(c.logical_bytes, 0) <> COALESCE(s.logical, 0)
   OR COALESCE(c.reserved_bytes, 0) <> COALESCE(s.reserved, 0)";

/// The counters of the database at `url` that differ from their recomputed sums.
pub async fn drift(url: &str) -> Vec<String> {
    let mut conn = sqlx::PgConnection::connect(url).await.unwrap();
    sqlx::query_scalar(DRIFT)
        .fetch_all(&mut conn)
        .await
        .unwrap()
}

/// Sweeps test database `name` (unless the test already failed), drops it, then fails the
/// test when a counter drifted. For a `Drop` impl: it runs inside the test's runtime, so the
/// work gets a runtime of its own.
pub fn sweep_and_drop(admin_url: &str, name: &str) {
    let sweep = !std::thread::panicking();
    let (admin_url, name) = (admin_url.to_owned(), name.to_owned());
    let cleanup = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (base, _) = admin_url.rsplit_once('/').unwrap();
            let drifted = if sweep {
                drift(&format!("{base}/{name}")).await
            } else {
                Vec::new()
            };
            let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
            let sql = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(&mut admin)
                .await
                .unwrap();
            drifted
        })
    });
    let drifted = cleanup
        .join()
        .unwrap_or_else(|_| vec!["the sweep or the drop failed".to_owned()]);
    assert_eq!(drifted, Vec::<String>::new(), "usage counters drifted");
}

/// Adds `size` stored bytes for `subject`, as the upload path counts a version that a test
/// seeds with SQL.
pub async fn count_seeded(
    conn: &mut sqlx::PgConnection,
    tenant: uuid::Uuid,
    subject: &str,
    size: i64,
) {
    sqlx::query(
        "INSERT INTO tenant_usage (tenant_id, logical_bytes, peak_bytes) VALUES ($1, $2, $2)
         ON CONFLICT (tenant_id) DO UPDATE
         SET logical_bytes = tenant_usage.logical_bytes + $2,
             peak_bytes = greatest(tenant_usage.peak_bytes, tenant_usage.logical_bytes + $2)",
    )
    .bind(tenant)
    .bind(size)
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO user_usage (tenant_id, subject_id, logical_bytes) VALUES ($1, $2, $3)
         ON CONFLICT (tenant_id, subject_id) DO UPDATE
         SET logical_bytes = user_usage.logical_bytes + $3",
    )
    .bind(tenant)
    .bind(subject)
    .bind(size)
    .execute(&mut *conn)
    .await
    .unwrap();
}
