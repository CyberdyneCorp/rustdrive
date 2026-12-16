//! Retention and legal hold's shard migrations (change `retention-legal-hold-worm`, task 1.1):
//! 1400 creates the four tables and gives every tenant its `tenant_retention` row, 1401 makes
//! the database refuse to delete held content, with plain SQL as the API role `rustdrive_api`,
//! and lets a move clear what it copied or left behind.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser: the tests switch to the group role);
//! skipped otherwise. Each test runs in its own fresh database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod moves_support;

use std::time::{Duration, Instant};

use rustdrive_domain::TenantId;
use rustdrive_postgres::MIGRATOR;
use sqlx::migrate::Migrator;
use sqlx::{Connection, Executor, PgConnection};
use uuid::Uuid;

use moves_support::{
    TestDb, api_conn, count, empty_db, seed, set_residency, shard_db, sqlstate, tenant,
};

const FIRST: i64 = 1400;

/// A refused deletion.
const RETAINED: Option<&str> = Some("RD002");
/// A forbidden change of the hold tables.
const FORBIDDEN: Option<&str> = Some("42501");

/// A shard migrated up to (not including) 1400.
async fn previous_release() -> Option<TestDb> {
    let db = empty_db().await?;
    let before: Vec<_> = MIGRATOR
        .iter()
        .filter(|m| m.version < FIRST)
        .cloned()
        .collect();
    Migrator::with_migrations(before)
        .run(db.pool())
        .await
        .unwrap();
    Some(db)
}

/// Runs several statements on a session of their own.
async fn script(db: &TestDb, sql: &str) {
    let mut conn = PgConnection::connect(&db.url).await.unwrap();
    conn.execute(sqlx::AssertSqlSafe(sql.to_owned()))
        .await
        .unwrap();
}

/// `(active_holds, has_retention)` of the tenant's row.
async fn retention_row(db: &TestDb, tenant: TenantId) -> Option<(i64, bool)> {
    sqlx::query_as("SELECT active_holds, has_retention FROM tenant_retention WHERE tenant_id = $1")
        .bind(tenant.as_uuid())
        .fetch_optional(db.pool())
        .await
        .unwrap()
}

/// What the seed (`every_kind.sql`) holds of a tenant: its one file, held from 1400 on.
struct Held {
    tenant: TenantId,
    file: Uuid,
    folder: Uuid,
    version: Uuid,
    blob: Uuid,
}

impl Held {
    async fn of(db: &TestDb, tenant: TenantId) -> Self {
        let (file, folder, version, blob) = sqlx::query_as(
            "SELECT n.id, n.parent_id, v.id, v.blob_id
             FROM nodes n JOIN versions v ON v.tenant_id = n.tenant_id AND v.node_id = n.id
             WHERE n.tenant_id = $1",
        )
        .bind(tenant.as_uuid())
        .fetch_one(db.pool())
        .await
        .unwrap();
        Self {
            tenant,
            file,
            folder,
            version,
            blob,
        }
    }

    /// Each way to delete the file's content or make it unreadable with plain SQL.
    fn deletions(&self) -> [(&'static str, String); 6] {
        let t = self.tenant;
        let (file, version, blob) = (self.file, self.version, self.blob);
        // The node's current version is a deferred key: `versions` alone can go first.
        let node = format!("DELETE FROM nodes WHERE tenant_id = '{t}' AND id = '{file}'");
        let tree = format!(
            "DELETE FROM nodes WHERE tenant_id = '{t}' AND id IN ('{file}', '{}')",
            self.folder
        );
        [
            ("the node", node),
            ("the node with its folder", tree),
            (
                "the version",
                format!("DELETE FROM versions WHERE tenant_id = '{t}' AND id = '{version}'"),
            ),
            (
                "the blob's key",
                format!(
                    "UPDATE blobs SET wrapped_dek = NULL, state = 'destroyed', locator = NULL
                     WHERE tenant_id = '{t}' AND id = '{blob}'"
                ),
            ),
            (
                "the key in use",
                format!(
                    "UPDATE tenant_keks SET wrapped = NULL, state = 'destroyed'
                     WHERE tenant_id = '{t}' AND version = 2"
                ),
            ),
            (
                "a retired key",
                format!(
                    "UPDATE tenant_keks SET wrapped = NULL, state = 'destroyed'
                     WHERE tenant_id = '{t}' AND version = 1"
                ),
            ),
        ]
    }

    /// What each deletion fails with as the API role; every one is rolled back.
    async fn outcomes(&self, api: &mut PgConnection) -> Vec<(&'static str, Option<String>)> {
        let mut outcomes = Vec::new();
        for (what, sql) in self.deletions() {
            assert_eq!(sqlstate(api, "BEGIN").await, None);
            outcomes.push((what, sqlstate(api, &sql).await));
            assert_eq!(sqlstate(api, "ROLLBACK").await, None);
        }
        outcomes
    }
}

#[track_caller]
fn assert_all(outcomes: &[(&'static str, Option<String>)], expected: Option<&str>, when: &str) {
    assert_eq!(outcomes.len(), 6);
    for (what, outcome) in outcomes {
        assert_eq!(outcome.as_deref(), expected, "{when}: {what}");
    }
}

#[tokio::test]
async fn a_populated_shard_migrates_and_behaves_as_before() {
    let Some(db) = previous_release().await else {
        return;
    };
    let (first, second) = (tenant(0xA1), tenant(0xA2));
    seed(&db, first, 2).await;
    seed(&db, second, 0).await;

    let applied = db.migrate().await.unwrap();
    assert_eq!(applied.first(), Some(&FIRST), "{applied:?}");
    assert!(applied.contains(&1401), "{applied:?}");
    for t in [first, second] {
        assert_eq!(retention_row(&db, t).await, Some((0, false)), "{t}");
        for table in ["retention_policies", "legal_holds", "legal_hold_targets"] {
            assert_eq!(
                count(&db, table, t).await,
                0,
                "an upgrade creates no {table}"
            );
        }
    }
    let again = db.migrate().await.unwrap();
    assert_eq!(again, Vec::<i64>::new(), "a second migrate applies nothing");
    assert_eq!(retention_row(&db, first).await, Some((0, false)));

    // Without a hold nothing is refused that was not before.
    let mut api = api_conn(&db).await;
    let held = Held::of(&db, first).await;
    assert_all(&held.outcomes(&mut api).await, None, "no hold");

    // A tenant created after the migration has its row too.
    let late = tenant(0xA3);
    seed(&db, late, 0).await;
    assert_eq!(
        retention_row(&db, late).await,
        Some((1, false)),
        "with its hold"
    );
}

#[tokio::test]
async fn the_api_role_cannot_delete_held_content_with_sql() {
    let Some(db) = shard_db().await else { return };
    let (t, free) = (tenant(0xB1), tenant(0xB2));
    seed(&db, t, 0).await;
    seed(&db, free, 0).await;
    let held = Held::of(&db, t).await;
    let mut api = api_conn(&db).await;
    assert_all(&held.outcomes(&mut api).await, RETAINED, "held");

    // The other tenant's hold is lifted: its content is free, the first one's still is not.
    let lift = format!(
        "UPDATE legal_holds SET released_by = 'admin', released_at = now(), release_reason = 'done'
         WHERE tenant_id = '{free}'"
    );
    assert_eq!(sqlstate(&mut api, &lift).await, None);
    assert_eq!(retention_row(&db, free).await, Some((0, false)));
    let freed = Held::of(&db, free).await;
    assert_all(&freed.outcomes(&mut api).await, None, "lifted");
    assert_all(&held.outcomes(&mut api).await, RETAINED, "still held");

    // The owner of the tables is refused too, short of disabling the triggers.
    let mut owner = PgConnection::connect(&db.url).await.unwrap();
    assert_all(&held.outcomes(&mut owner).await, RETAINED, "the owner");
}

/// The short cut for tenants without holds cannot be used to get past them.
#[tokio::test]
async fn the_hold_tables_only_take_new_rows_and_one_release() {
    let Some(db) = shard_db().await else { return };
    let t = tenant(0xC1);
    seed(&db, t, 0).await;
    let mut api = api_conn(&db).await;
    let per_tenant = |sql: &str| format!("{sql} WHERE tenant_id = '{t}'");
    for sql in [
        "DELETE FROM legal_holds",
        "DELETE FROM legal_hold_targets",
        "DELETE FROM tenant_retention",
        "UPDATE legal_holds SET name = 'other'",
        "UPDATE legal_holds SET reason = 'other', released_by = 'x', released_at = now(),
                                release_reason = 'x'",
        "UPDATE legal_hold_targets SET node_id = gen_random_uuid(), subject_id = NULL,
                                       kind = 'file'",
    ] {
        let refused = sqlstate(&mut api, &per_tenant(sql)).await;
        assert_eq!(refused.as_deref(), FORBIDDEN, "{sql}");
    }
    // A written count is replaced by the real one.
    let clear = per_tenant("UPDATE tenant_retention SET active_holds = 0");
    assert_eq!(sqlstate(&mut api, &clear).await, None);
    assert_eq!(retention_row(&db, t).await, Some((1, false)));
    let retained = per_tenant("UPDATE tenant_retention SET has_retention = true");
    assert_eq!(sqlstate(&mut api, &retained).await, None);
    let withdrawn = per_tenant("UPDATE tenant_retention SET has_retention = false");
    assert_eq!(sqlstate(&mut api, &withdrawn).await.as_deref(), FORBIDDEN);

    // A row that went missing (only replication or a superuser can do it) hides no hold.
    script(
        &db,
        "SET session_replication_role = replica; DELETE FROM tenant_retention;
         SET session_replication_role = origin;",
    )
    .await;
    let held = Held::of(&db, t).await;
    assert_all(&held.outcomes(&mut api).await, RETAINED, "no row");

    // Lifting: once, stamped with the database's time, and never undone.
    let lift = per_tenant(
        "UPDATE legal_holds SET released_by = 'admin', released_at = '2000-01-01',
                                release_reason = 'done'",
    );
    assert_eq!(sqlstate(&mut api, &lift).await, None);
    let recent: bool =
        sqlx::query_scalar("SELECT released_at > now() - interval '1 hour' FROM legal_holds")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert!(recent, "a release cannot be dated back past its grace");
    assert_eq!(
        sqlstate(&mut api, &lift).await.as_deref(),
        FORBIDDEN,
        "twice"
    );
    let undo = per_tenant(
        "UPDATE legal_holds SET released_by = NULL, released_at = NULL, release_reason = NULL",
    );
    assert_eq!(
        sqlstate(&mut api, &undo).await.as_deref(),
        FORBIDDEN,
        "undone"
    );
    let target = format!(
        "INSERT INTO legal_hold_targets (tenant_id, hold_id, kind, subject_id, added_by)
         SELECT tenant_id, id, 'user', 'late', 'admin' FROM legal_holds WHERE tenant_id = '{t}'"
    );
    assert_eq!(sqlstate(&mut api, &target).await.as_deref(), FORBIDDEN);
    let born_lifted = format!(
        "INSERT INTO legal_holds (tenant_id, id, name, reason, placed_by, released_by, released_at,
                                  release_reason)
         VALUES ('{t}', gen_random_uuid(), 'n', 'r', 'a', 'a', now(), 'r')"
    );
    assert_eq!(sqlstate(&mut api, &born_lifted).await.as_deref(), FORBIDDEN);
}

/// R5 and R19: a move clears its partial copy on the destination, and the departed purge the
/// rows left on the source; `active` and `fenced` protect.
#[tokio::test]
async fn departed_and_importing_tenants_can_be_cleared() {
    let Some(db) = shard_db().await else { return };
    let t = tenant(0xD1);
    seed(&db, t, 0).await;
    let held = Held::of(&db, t).await;
    let mut api = api_conn(&db).await;
    for (state, expected) in [
        ("fenced", RETAINED),
        ("departed", None),
        ("importing", None),
        ("active", RETAINED),
    ] {
        set_residency(&db, t, state, Duration::ZERO).await;
        assert_all(&held.outcomes(&mut api).await, expected, state);
        assert_eq!(sqlstate(&mut api, "BEGIN").await, None);
        for table in [
            "tenant_retention",
            "legal_hold_targets",
            "legal_holds",
            "retention_policies",
        ] {
            assert_eq!(sqlstate(&mut api, "SAVEPOINT s").await, None);
            let sql = format!("DELETE FROM {table} WHERE tenant_id = '{t}'");
            let outcome = sqlstate(&mut api, &sql).await;
            let expected = if table == "retention_policies" || expected.is_none() {
                None
            } else {
                FORBIDDEN
            };
            assert_eq!(outcome.as_deref(), expected, "{state}: {table}");
            if outcome.is_some() {
                assert_eq!(sqlstate(&mut api, "ROLLBACK TO s").await, None);
            }
        }
        assert_eq!(sqlstate(&mut api, "ROLLBACK").await, None);
    }
}

/// A copy into an `importing` shard keeps the source's rows as they are, in any order.
#[tokio::test]
async fn an_importing_tenants_rows_are_taken_as_they_come() {
    let Some(db) = shard_db().await else { return };
    let t = tenant(0xE1);
    set_residency(&db, t, "importing", Duration::ZERO).await;
    let mut api = api_conn(&db).await;
    for sql in [
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ('{t}', 'o', 'O', 'o', 'k', '\\x00', '\\x00', '\\x00')",
        "DELETE FROM tenant_retention WHERE tenant_id = '{t}'",
        "INSERT INTO tenant_retention (tenant_id, active_holds, has_retention)
         VALUES ('{t}', 2, true)",
        "INSERT INTO legal_holds (tenant_id, id, name, reason, placed_by, released_by, released_at,
                                  release_reason)
         VALUES ('{t}', gen_random_uuid(), 'n', 'r', 'a', 'a', '2026-01-01', 'r')",
        "INSERT INTO legal_hold_targets (tenant_id, hold_id, kind, subject_id, added_by)
         SELECT tenant_id, id, 'user', 'u', 'a' FROM legal_holds",
    ] {
        let sql = sql.replace("{t}", &t.to_string());
        assert_eq!(sqlstate(&mut api, &sql).await, None, "{sql}");
    }
    assert_eq!(retention_row(&db, t).await, Some((2, true)), "verbatim");
}

#[tokio::test]
async fn the_triggers_wait_a_bounded_time_for_their_locks() {
    let Some(db) = empty_db().await else { return };
    let before: Vec<_> = MIGRATOR
        .iter()
        .filter(|m| m.version < 1401)
        .cloned()
        .collect();
    Migrator::with_migrations(before)
        .run(db.pool())
        .await
        .unwrap();
    let mut writer = PgConnection::connect(&db.url).await.unwrap();
    for sql in ["BEGIN", "LOCK TABLE versions IN ROW EXCLUSIVE MODE"] {
        assert_eq!(sqlstate(&mut writer, sql).await, None);
    }
    let started = Instant::now();
    let err = db.migrate().await.unwrap_err().to_string();
    assert!(err.contains("lock timeout"), "{err}");
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "{:?}",
        started.elapsed()
    );
}

/// Regression (1408): deleting a version read every node of the tenant, because no index stood
/// behind the foreign key of `nodes.current_version_id`. Every key that points at a version has
/// one, or each deleted version reads the referencing table.
#[tokio::test]
async fn deleting_a_version_has_an_index_behind_every_key_that_points_at_it() {
    let Some(db) = shard_db().await else { return };
    let without: Vec<String> = sqlx::query_scalar(
        "SELECT c.conrelid::regclass || '.' || c.conname FROM pg_constraint c
         WHERE c.contype = 'f' AND c.confrelid = 'versions'::regclass
           AND NOT EXISTS (
               SELECT 1 FROM pg_index i
               WHERE i.indrelid = c.conrelid AND i.indisvalid
                 AND (i.indkey::int2[])[0:cardinality(c.conkey) - 1] @> c.conkey)
         ORDER BY 1",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert!(without.is_empty(), "{without:?}");
}
