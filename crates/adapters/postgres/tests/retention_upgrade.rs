//! An installation upgraded to the retention release that sets no policy and places no hold
//! behaves as before (retention task 6.3; specs "Defaults keep existing behavior" and "Upgrade").
//! Files, one with 200 versions, and trash are written on the previous release's schema, then the
//! retention migrations run:
//!
//! - the trash purge takes what is older than the installation's period and nothing else, and
//!   version pruning takes nothing, ten years later too;
//! - every deletion that a hold would refuse goes through: a version, a folder, the whole trash,
//!   one blob's key and the tenant's keys, and nothing is recorded as refused.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL`; skipped otherwise.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod holds_support;
mod moves_support;
mod usage_support;

use std::time::Duration;

use rustdrive_application::fakes::FakeSingletonLock;
use rustdrive_application::jobs::SingletonTask;
use rustdrive_application::ports::SingletonLock as _;
use rustdrive_application::usecases::keys::{KeyManager, ShredTarget};
use rustdrive_application::usecases::tree::{
    EmptiedTrash, TrashPurge, delete_node, empty_trash, trash_node,
};
use rustdrive_application::usecases::versions::{VersionPrune, VersionRef, delete_version};
use rustdrive_domain::{NodeId, SubjectId, VersionId};
use rustdrive_postgres::MIGRATOR;
use sqlx::migrate::Migrator;
use uuid::Uuid;

use holds_support::{Stack, stack_on};
use moves_support::empty_db;

/// The first migration of the retention release.
const FIRST: i64 = 1400;
const DAY: Duration = Duration::from_hours(24);
/// The installation's trash period.
const PERIOD: Duration = Duration::from_hours(30 * 24);
const VERSIONS: usize = 200;

/// The tenant's files on the previous release.
struct Files {
    /// 200 versions.
    long: NodeId,
    /// A folder with a file.
    folder: NodeId,
    /// In the trash for 29 and for 31 days.
    recent: NodeId,
    old: NodeId,
}

/// The use cases over a shard of the previous release, and what it held.
async fn previous_release() -> Option<(Stack, Files)> {
    let db = empty_db().await?;
    let before = MIGRATOR.iter().filter(|m| m.version < FIRST).cloned();
    let before = Migrator::with_migrations(before.collect());
    before.run(db.pool()).await.unwrap();
    let s = stack_on(db).await;
    let long = s.upload(s.root, "long.txt", b"draft").await.unwrap().id;
    for n in 2..=VERSIONS {
        let text: &'static [u8] = format!("draft {n}").leak().as_bytes();
        s.new_version(long, text).await;
    }
    let folder = s.folder(s.root, "folder").await;
    s.upload(folder, "in it.txt", b"in it").await.unwrap();
    let files = Files {
        long,
        folder,
        recent: trashed_for(&s, "recent.txt", 29).await,
        old: trashed_for(&s, "old.txt", 31).await,
    };
    Some((s, files))
}

/// A file trashed `days` ago. The rows are written as that release's use case did: this one's
/// takes the lock the migration brings.
async fn trashed_for(s: &Stack, name: &str, days: i32) -> NodeId {
    let file = s.upload(s.root, name, b"rubbish").await.unwrap().id;
    s.execute(format!(
        "UPDATE nodes SET trashed_at = now() - interval '{days} days', trashed_by = 'alice',
                          trash_root_id = id WHERE id = '{file}'"
    ))
    .await;
    file
}

async fn tick(task: &dyn SingletonTask) {
    let lock = FakeSingletonLock::default();
    let mut guard = lock.try_acquire(task.name()).await.unwrap().unwrap();
    task.tick(guard.as_mut()).await.unwrap();
}

async fn purge_and_prune(s: &Stack) {
    let (uow, clock) = (s.services.uow.clone(), s.clock.clone());
    tick(&TrashPurge::new(uow.clone(), clock.clone(), PERIOD)).await;
    tick(&VersionPrune::new(uow, clock, DAY)).await;
}

async fn version_number(s: &Stack, file: NodeId, number: i32) -> VersionId {
    let sql = "SELECT id FROM versions WHERE node_id = $1 AND number = $2";
    let id: Uuid = sqlx::query_scalar(sql)
        .bind(file.as_uuid())
        .bind(number)
        .fetch_one(s.db.pool())
        .await
        .unwrap();
    VersionId::from_uuid(id)
}

#[tokio::test]
async fn an_upgrade_without_policies_changes_nothing() {
    let Some((s, files)) = previous_release().await else {
        return;
    };
    let applied = s.db.migrate().await.unwrap();
    assert_eq!(applied.first(), Some(&FIRST), "{applied:?}");

    purge_and_prune(&s).await;
    assert!(!s.exists(files.old).await, "trashed for 31 days");
    assert!(s.exists(files.recent).await, "trashed for 29 days");
    s.clock.advance(3_650 * DAY);
    purge_and_prune(&s).await;
    assert!(!s.exists(files.recent).await);
    assert_eq!(s.contents(files.long).await.len(), VERSIONS);

    every_deletion_goes_through(&s, &files).await;
    for table in ["retention_policies", "legal_holds", "legal_hold_targets"] {
        let rows = s.number(&format!("SELECT count(*) FROM {table}")).await;
        assert_eq!(rows, 0, "{table}");
    }
    let refused = "SELECT count(*) FROM events WHERE kind = 'retention.refused'";
    assert_eq!(s.number(refused).await, 0);
    s.assert_counted("after the upgrade").await;
}

async fn every_deletion_goes_through(s: &Stack, files: &Files) {
    let (services, alice) = (&s.services, &s.alice);
    let second = VersionRef {
        file: files.long,
        version: version_number(s, files.long, 2).await,
    };
    delete_version(services, alice, second).await.unwrap();
    assert_eq!(s.contents(files.long).await.len(), VERSIONS - 1);
    delete_node(services, alice, files.folder).await.unwrap();
    assert!(!s.exists(files.folder).await);
    let rubbish = s.upload(s.root, "more.txt", b"more").await.unwrap().id;
    trash_node(services, alice, rubbish).await.unwrap();
    let emptied = empty_trash(services, alice, s.drive).await.unwrap();
    assert_eq!(emptied, EmptiedTrash { items: 1, kept: 0 });

    let (keys, who) = (KeyManager::from_services(services), SubjectId::new("keys"));
    let version = version_number(s, files.long, 1).await;
    let tenant = ShredTarget::Tenant {
        confirm: s.tenant(),
    };
    for target in [ShredTarget::Blob { version }, tenant] {
        keys.shred(s.tenant(), &who, target).await.unwrap();
    }
}
