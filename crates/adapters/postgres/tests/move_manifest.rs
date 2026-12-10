//! The tenant-move table manifest (phase 8, decision T17, task 6.3): every table of a migrated
//! shard has a rule, in an order that respects its foreign keys, and a migration that adds a
//! table without a rule, or a key the order breaks, fails the check.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL`; skipped otherwise. Each test runs in its own fresh
//! database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod moves_support;

use std::borrow::Cow;

use rustdrive_postgres::MIGRATOR;
use rustdrive_postgres::moves::manifest;
use sqlx::SqlSafeStr;
use sqlx::migrate::{Migration, MigrationType, Migrator};

use moves_support::{empty_db, shard_db};

/// The shard migrations plus `sql` as one more, as a later phase would add it.
fn with_scratch_migration(sql: &'static str) -> Migrator {
    let mut migrations: Vec<Migration> = MIGRATOR.iter().cloned().collect();
    migrations.push(Migration::new(
        9_999,
        Cow::Borrowed("scratch"),
        MigrationType::Simple,
        sql.into_sql_str(),
        false,
    ));
    Migrator::with_migrations(migrations)
}

#[tokio::test]
async fn every_shard_table_has_a_rule_in_foreign_key_order() {
    let Some(db) = shard_db().await else { return };
    let problems = manifest::check(db.pool()).await.unwrap();
    assert_eq!(problems, Vec::<String>::new());
}

#[tokio::test]
async fn a_migration_adding_a_table_without_a_rule_fails_the_check() {
    let Some(db) = empty_db().await else { return };
    with_scratch_migration(
        "CREATE TABLE widgets (
             tenant_id uuid NOT NULL REFERENCES tenants (id),
             id uuid NOT NULL,
             PRIMARY KEY (tenant_id, id)
         )",
    )
    .run(db.pool())
    .await
    .unwrap();

    let problems = manifest::check(db.pool()).await.unwrap();

    assert_eq!(
        problems,
        ["table widgets has no rule in the move manifest"],
        "the new table is named"
    );
}

#[tokio::test]
async fn a_key_to_a_table_copied_later_fails_the_check() {
    let Some(db) = empty_db().await else { return };
    // `groups` is copied before `nodes`: a group pointing at a node would arrive first.
    with_scratch_migration(
        "ALTER TABLE groups ADD COLUMN home_id uuid,
             ADD FOREIGN KEY (tenant_id, home_id) REFERENCES nodes (tenant_id, id)",
    )
    .run(db.pool())
    .await
    .unwrap();

    let problems = manifest::check(db.pool()).await.unwrap();

    assert_eq!(
        problems,
        ["table groups references nodes, which the move manifest copies later"]
    );
}

#[tokio::test]
async fn a_copied_column_drawing_from_a_sequence_fails_the_check() {
    let Some(db) = empty_db().await else { return };
    // The move would copy the values but never advance the destination's sequence.
    with_scratch_migration("ALTER TABLE labels ADD COLUMN rank bigserial")
        .run(db.pool())
        .await
        .unwrap();

    let problems = manifest::check(db.pool()).await.unwrap();

    assert_eq!(
        problems,
        ["column labels.rank draws from a sequence the move does not advance"]
    );
}
