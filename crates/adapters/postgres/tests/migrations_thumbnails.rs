//! Thumbnails' shard migration (change `thumbnails-previews`, task 2.1): 1500 creates the empty
//! `thumbnails` table on a populated shard and a second run applies nothing; its rows keep to
//! their states, and neither foreign key cascades, so a source or a picture whose row is still
//! there cannot be deleted.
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

const FIRST: i64 = 1500;

/// A foreign key refused the statement.
const REFERENCED: Option<&str> = Some("23503");
/// A CHECK refused the row.
const CHECKED: Option<&str> = Some("23514");

/// A shard migrated up to (not including) 1500.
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

/// The seeded file's blob (the source) and the blob of its picture (`every_kind.sql`).
async fn blobs(db: &TestDb, tenant: TenantId) -> (Uuid, Uuid) {
    sqlx::query_as(
        "SELECT source_blob_id, blob_id FROM thumbnails
         WHERE tenant_id = $1 AND state = 'ready'",
    )
    .bind(tenant.as_uuid())
    .fetch_one(db.pool())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_populated_shard_migrates_once_and_gains_an_empty_table() {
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
    for t in [first, second] {
        assert_eq!(
            count(&db, "thumbnails", t).await,
            0,
            "an upgrade makes none"
        );
    }
    assert_eq!(count(&db, "blobs", first).await, blobs_before);
    let again = db.migrate().await.unwrap();
    assert_eq!(again, Vec::<i64>::new(), "a second migrate applies nothing");

    // A tenant seeded after the migration has its thumbnails, which the API role may write.
    let late = tenant(0xA3);
    seed(&db, late, 0).await;
    assert_eq!(count(&db, "thumbnails", late).await, 2);
    let mut api = api_conn(&db).await;
    let update = format!(
        "UPDATE thumbnails SET retry_at = now() WHERE tenant_id = '{late}' AND state = 'failed'"
    );
    assert_eq!(sqlstate(&mut api, &update).await, None);
}

/// TH8: a forgotten `drop_thumbnails` fails loudly, for the source and for the picture alike.
#[tokio::test]
async fn neither_blob_of_a_thumbnail_can_be_deleted_while_its_row_is_there() {
    let Some(db) = shard_db().await else { return };
    let t = tenant(0xB1);
    seed(&db, t, 0).await;
    let (_, picture) = blobs(&db, t).await;
    // A source no version uses any more (the seeded file's is held), with a refused thumbnail.
    let source = Uuid::from_u128(0xB1B);
    let mut api = api_conn(&db).await;
    let setup = format!(
        "INSERT INTO blobs (tenant_id, id, object_key, size, refcount, wrapped_dek, kek_version,
                            cipher, segment_size)
         VALUES ('{t}', '{source}', 't/x/orphan', 3, 0, '\\x01', 2, 'xchacha20poly1305', 65536);
         INSERT INTO thumbnails (tenant_id, source_blob_id, size, state, reason, decoder_version)
         VALUES ('{t}', '{source}', 512, 'refused', 'unsupported', 1)"
    );
    for sql in setup.split(';') {
        assert_eq!(sqlstate(&mut api, sql).await, None, "{sql}");
    }
    let delete =
        |blob: Uuid| format!("DELETE FROM blobs WHERE tenant_id = '{t}' AND id = '{blob}'");
    for blob in [source, picture] {
        assert_eq!(
            sqlstate(&mut api, &delete(blob)).await.as_deref(),
            REFERENCED
        );
    }
    let rows = format!("DELETE FROM thumbnails WHERE tenant_id = '{t}'");
    assert_eq!(sqlstate(&mut api, &rows).await, None);
    for blob in [source, picture] {
        assert_eq!(
            sqlstate(&mut api, &delete(blob)).await,
            None,
            "once the row is gone"
        );
    }
}

/// The values after `(tenant, source, size)` of rows in each state and of rows that break one,
/// with the SQLSTATE each gets.
fn rows(source: Uuid, picture: Uuid) -> Vec<(&'static str, String, Option<&'static str>)> {
    vec![
        (
            "ready",
            format!("'ready', '{picture}', 1, 1, NULL, 1, NULL"),
            None,
        ),
        (
            "refused",
            "'refused', NULL, NULL, NULL, 'damaged', 1, NULL".into(),
            None,
        ),
        (
            "failed",
            "'failed', NULL, NULL, NULL, 'error', 1, now()".into(),
            None,
        ),
        (
            "ready without a picture",
            "'ready', NULL, 1, 1, NULL, 1, NULL".into(),
            CHECKED,
        ),
        (
            "ready without its size",
            format!("'ready', '{picture}', NULL, 1, NULL, 1, NULL"),
            CHECKED,
        ),
        (
            "ready with a reason",
            format!("'ready', '{picture}', 1, 1, 'damaged', 1, NULL"),
            CHECKED,
        ),
        (
            "refused for a timeout",
            "'refused', NULL, NULL, NULL, 'timeout', 1, NULL".into(),
            CHECKED,
        ),
        (
            "refused with a retry",
            "'refused', NULL, NULL, NULL, 'damaged', 1, now()".into(),
            CHECKED,
        ),
        (
            "failed for the file",
            "'failed', NULL, NULL, NULL, 'damaged', 1, now()".into(),
            CHECKED,
        ),
        (
            "failed without a retry",
            "'failed', NULL, NULL, NULL, 'error', 1, NULL".into(),
            CHECKED,
        ),
        (
            "an unknown reason",
            "'refused', NULL, NULL, NULL, 'bored', 1, NULL".into(),
            CHECKED,
        ),
        (
            "no decoder",
            "'refused', NULL, NULL, NULL, 'damaged', 0, NULL".into(),
            CHECKED,
        ),
        (
            "its own picture",
            format!("'ready', '{source}', 1, 1, NULL, 1, NULL"),
            CHECKED,
        ),
        (
            "an unknown picture",
            format!("'ready', '{}', 1, 1, NULL, 1, NULL", Uuid::nil()),
            REFERENCED,
        ),
    ]
}

#[tokio::test]
async fn a_row_keeps_to_its_state() {
    let Some(db) = shard_db().await else { return };
    let t = tenant(0xC1);
    seed(&db, t, 0).await;
    let (source, picture) = blobs(&db, t).await;
    let insert = |values: &str| {
        format!(
            "INSERT INTO thumbnails (tenant_id, source_blob_id, size, state, blob_id, width,
                                     height, reason, decoder_version, retry_at)
             VALUES ('{t}', '{source}', 128, {values})"
        )
    };
    let clear = format!("DELETE FROM thumbnails WHERE tenant_id = '{t}'");
    let mut api = api_conn(&db).await;
    for (what, values, expected) in rows(source, picture) {
        assert_eq!(sqlstate(&mut api, "BEGIN").await, None);
        // The seeded row holds the picture: a picture belongs to one thumbnail.
        assert_eq!(sqlstate(&mut api, &clear).await, None);
        let outcome = sqlstate(&mut api, &insert(&values)).await;
        assert_eq!(outcome.as_deref(), expected, "{what}");
        assert_eq!(sqlstate(&mut api, "ROLLBACK").await, None);
    }
}

#[tokio::test]
async fn the_keys_hold_the_tenant_and_a_picture_belongs_to_one_thumbnail() {
    let Some(db) = shard_db().await else { return };
    let (t, other) = (tenant(0xC1), tenant(0xC2));
    seed(&db, t, 0).await;
    seed(&db, other, 0).await;
    let (source, picture) = blobs(&db, t).await;
    let mut api = api_conn(&db).await;
    let foreign = format!(
        "INSERT INTO thumbnails (tenant_id, source_blob_id, size, state, reason, decoder_version)
         VALUES ('{other}', '{source}', 128, 'refused', 'damaged', 1)"
    );
    assert_eq!(sqlstate(&mut api, &foreign).await.as_deref(), REFERENCED);
    let shared = format!(
        "INSERT INTO thumbnails (tenant_id, source_blob_id, size, state, blob_id, width, height,
                                 decoder_version)
         VALUES ('{t}', '{source}', 128, 'ready', '{picture}', 1, 1, 1)"
    );
    assert_eq!(sqlstate(&mut api, &shared).await.as_deref(), Some("23505"));
}
