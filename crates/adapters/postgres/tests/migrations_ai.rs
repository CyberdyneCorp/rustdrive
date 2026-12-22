//! AI insights' shard migration (change `ai-metadata-pipeline`, task 2.1): 1600 creates the
//! empty tables `tenant_ai`, `ai_insights` and `ai_usage` on a populated shard and a second run
//! applies nothing; rows keep to their states, and no foreign key cascades, so a source or a
//! document whose row is still there cannot be deleted.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser: the tests switch to the group role);
//! skipped otherwise. Each test runs in its own fresh database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod moves_support;

use rustdrive_domain::TenantId;
use rustdrive_postgres::MIGRATOR;
use sqlx::migrate::Migrator;
use uuid::Uuid;

use moves_support::{TestDb, api_conn, count, empty_db, seed, shard_db, sqlstate, tenant};

const FIRST: i64 = 1600;
const TABLES: [&str; 3] = ["tenant_ai", "ai_insights", "ai_usage"];

/// A foreign key refused the statement.
const REFERENCED: Option<&str> = Some("23503");
/// A CHECK refused the row.
const CHECKED: Option<&str> = Some("23514");
const NOT_NULL: Option<&str> = Some("23502");

/// A shard migrated up to (not including) 1600.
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

/// The seeded file's blob (the source) and the blob of its document (`every_kind.sql`).
async fn blobs(db: &TestDb, tenant: TenantId) -> (Uuid, Uuid) {
    sqlx::query_as("SELECT source_blob_id, blob_id FROM ai_insights WHERE tenant_id = $1")
        .bind(tenant.as_uuid())
        .fetch_one(db.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_populated_shard_migrates_once_and_gains_empty_tables() {
    let Some(db) = previous_release().await else {
        return;
    };
    let (first, second) = (tenant(0xA1), tenant(0xA2));
    seed(&db, first, 2).await;
    seed(&db, second, 0).await;
    let blobs_before = count(&db, "blobs", first).await;

    let applied = db.migrate().await.unwrap();
    let expected: Vec<i64> = MIGRATOR
        .iter()
        .map(|m| m.version)
        .filter(|v| *v >= FIRST)
        .collect();
    assert_eq!(applied, expected);
    assert_eq!(applied.first(), Some(&FIRST), "{applied:?}");
    for table in TABLES {
        for t in [first, second] {
            assert_eq!(count(&db, table, t).await, 0, "{table}: an upgrade");
        }
    }
    assert_eq!(count(&db, "blobs", first).await, blobs_before);
    let again = db.migrate().await.unwrap();
    assert_eq!(again, Vec::<i64>::new(), "a second migrate applies nothing");

    // A tenant seeded after the migration has its rows, which the API role may write.
    let late = tenant(0xA3);
    seed(&db, late, 0).await;
    let mut api = api_conn(&db).await;
    for (table, set) in [
        ("tenant_ai", "lapsed_at = now()"),
        ("ai_insights", "input_tokens = 1"),
        ("ai_usage", "files = files + 1"),
    ] {
        assert_eq!(count(&db, table, late).await, 1, "{table}");
        let update = format!("UPDATE {table} SET {set} WHERE tenant_id = '{late}'");
        assert_eq!(sqlstate(&mut api, &update).await, None, "{table}");
    }
}

/// AI10: a deletion that forgot the insights fails loudly, for the source and for the document
/// alike.
#[tokio::test]
async fn neither_blob_of_an_insight_can_be_deleted_while_its_row_is_there() {
    let Some(db) = shard_db().await else { return };
    let t = tenant(0xB1);
    seed(&db, t, 0).await;
    let (_, document) = blobs(&db, t).await;
    // A source no version uses any more (the seeded file's is held), with a refused record.
    let source = Uuid::from_u128(0xB1B);
    let mut api = api_conn(&db).await;
    let setup = format!(
        "INSERT INTO blobs (tenant_id, id, object_key, size, refcount, wrapped_dek, kek_version,
                            cipher, segment_size)
         VALUES ('{t}', '{source}', 't/x/orphan', 3, 0, '\\x01', 2, 'xchacha20poly1305', 65536);
         INSERT INTO ai_insights (tenant_id, source_blob_id, state, reason, pipeline_version,
                                  provider_id)
         VALUES ('{t}', '{source}', 'refused', 'no_text', 1, 'gateway')"
    );
    for sql in setup.split(';') {
        assert_eq!(sqlstate(&mut api, sql).await, None, "{sql}");
    }
    let delete =
        |blob: Uuid| format!("DELETE FROM blobs WHERE tenant_id = '{t}' AND id = '{blob}'");
    for blob in [source, document] {
        assert_eq!(
            sqlstate(&mut api, &delete(blob)).await.as_deref(),
            REFERENCED
        );
    }
    let rows = format!("DELETE FROM ai_insights WHERE tenant_id = '{t}'");
    assert_eq!(sqlstate(&mut api, &rows).await, None);
    for blob in [source, document] {
        assert_eq!(
            sqlstate(&mut api, &delete(blob)).await,
            None,
            "once the row is gone"
        );
    }
}

/// `state, reason, blob_id, models, truncated, retry_at, node_id, version_id, requested_by` of
/// rows in each state and of rows that break one, with the SQLSTATE each gets.
fn rows(source: Uuid, document: Uuid) -> Vec<(&'static str, String, Option<&'static str>)> {
    let ready =
        |blob: Uuid| format!("'ready', NULL, '{blob}', '{{chat}}', true, NULL, NULL, NULL, NULL");
    let id = Uuid::from_u128(1);
    let of = |state: &str, reason: &str, rest: &str| {
        format!("'{state}', '{reason}', NULL, '{{}}', {rest}")
    };
    let asked = format!("false, now(), '{id}', '{id}', 'alice'");
    let none = "false, NULL, NULL, NULL, NULL";
    let retry = "false, now(), NULL, NULL, NULL";
    vec![
        ("ready", ready(document), None),
        ("refused", of("refused", "damaged", none), None),
        ("failed", of("failed", "bad_answer", retry), None),
        ("waiting", of("waiting", "gateway_down", &asked), None),
        (
            "ready without a document",
            "'ready', NULL, NULL, '{chat}', false, NULL, NULL, NULL, NULL".into(),
            CHECKED,
        ),
        (
            "ready with a reason",
            format!("'ready', 'error', '{document}', '{{chat}}', {none}"),
            CHECKED,
        ),
        (
            "ready without a model",
            format!("'ready', NULL, '{document}', '{{}}', {none}"),
            CHECKED,
        ),
        (
            "refused, cut",
            of("refused", "damaged", "true, NULL, NULL, NULL, NULL"),
            CHECKED,
        ),
        (
            "refused for the gateway",
            of("refused", "gateway_down", none),
            CHECKED,
        ),
        (
            "refused with a retry",
            of("refused", "damaged", retry),
            CHECKED,
        ),
        (
            "failed for the file",
            of("failed", "damaged", retry),
            CHECKED,
        ),
        (
            "failed without a retry",
            of("failed", "error", none),
            CHECKED,
        ),
        (
            "failed with a request",
            of("failed", "error", &asked),
            CHECKED,
        ),
        (
            "waiting for a bad answer",
            of("waiting", "bad_answer", &asked),
            CHECKED,
        ),
        (
            "waiting for nobody",
            of("waiting", "gateway_down", retry),
            CHECKED,
        ),
        ("an unknown reason", of("refused", "bored", none), CHECKED),
        ("an unknown state", of("pending", "error", none), CHECKED),
        ("its own document", ready(source), CHECKED),
        ("an unknown document", ready(Uuid::nil()), REFERENCED),
    ]
}

#[tokio::test]
async fn a_row_keeps_to_its_state() {
    let Some(db) = shard_db().await else { return };
    let t = tenant(0xC1);
    seed(&db, t, 0).await;
    let (source, document) = blobs(&db, t).await;
    let insert = |values: &str| {
        format!(
            "INSERT INTO ai_insights (tenant_id, source_blob_id, pipeline_version, provider_id,
                                      state, reason, blob_id, models, truncated, retry_at,
                                      node_id, version_id, requested_by)
             VALUES ('{t}', '{source}', 1, 'gateway', {values})"
        )
    };
    let clear = format!("DELETE FROM ai_insights WHERE tenant_id = '{t}'");
    let mut api = api_conn(&db).await;
    for (what, values, expected) in rows(source, document) {
        assert_eq!(sqlstate(&mut api, "BEGIN").await, None);
        assert_eq!(sqlstate(&mut api, &clear).await, None);
        let outcome = sqlstate(&mut api, &insert(&values)).await;
        assert_eq!(outcome.as_deref(), expected, "{what}");
        assert_eq!(sqlstate(&mut api, "ROLLBACK").await, None);
    }
}

#[tokio::test]
async fn consents_and_counts_keep_to_their_rules() {
    let Some(db) = shard_db().await else { return };
    let t = tenant(0xC1);
    seed(&db, t, 0).await;
    let mut api = api_conn(&db).await;
    let consent = |set: &str| format!("UPDATE tenant_ai SET {set} WHERE tenant_id = '{t}'");
    let usage = |set: &str| format!("UPDATE ai_usage SET {set} WHERE tenant_id = '{t}'");
    let cases = [
        (
            consent("withdrawn_by = 'eve', withdrawn_at = now()"),
            None,
            "a withdrawal",
        ),
        (
            consent("withdrawn_by = NULL"),
            CHECKED,
            "a withdrawal by nobody",
        ),
        (consent("notice_sha256 = '\\x00'"), CHECKED, "a short hash"),
        (consent("provider_id = 'A B'"), CHECKED, "a provider ID"),
        (consent("consented_by = NULL"), NOT_NULL, "by nobody"),
        (usage("files = -1"), CHECKED, "fewer than no files"),
        (usage("input_tokens = -1"), CHECKED, "input tokens"),
        (usage("output_tokens = -1"), CHECKED, "output tokens"),
    ];
    for (sql, expected, what) in cases {
        let outcome = sqlstate(&mut api, &sql).await;
        assert_eq!(outcome.as_deref(), expected, "{what}");
    }
}

#[tokio::test]
async fn the_keys_hold_the_tenant_and_a_document_belongs_to_one_record() {
    let Some(db) = shard_db().await else { return };
    let (t, other) = (tenant(0xC1), tenant(0xC2));
    seed(&db, t, 0).await;
    seed(&db, other, 0).await;
    let (source, document) = blobs(&db, t).await;
    let mut api = api_conn(&db).await;
    let foreign = format!(
        "INSERT INTO ai_insights (tenant_id, source_blob_id, state, reason, pipeline_version,
                                  provider_id)
         VALUES ('{other}', '{source}', 'refused', 'damaged', 1, 'gateway')"
    );
    assert_eq!(sqlstate(&mut api, &foreign).await.as_deref(), REFERENCED);
    // Any other blob of the tenant as the source: the document is taken.
    let shared = format!(
        "INSERT INTO ai_insights (tenant_id, source_blob_id, state, blob_id, pipeline_version,
                                  provider_id, models)
         SELECT tenant_id, id, 'ready', '{document}', 1, 'gateway', '{{chat}}'
         FROM blobs WHERE tenant_id = '{t}' AND id NOT IN ('{source}', '{document}') LIMIT 1"
    );
    assert_eq!(sqlstate(&mut api, &shared).await.as_deref(), Some("23505"));
}
