//! Holds placed while something deletes (retention task 2.5, R5): whatever is covered when the
//! hold's success answer arrives is there for good, and what is left of a delete in parts is a
//! consistent tree.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser); skipped otherwise. Each test runs in its
//! own fresh database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod holds_support;
mod moves_support;
mod usage_support;

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::fakes::FakeSingletonLock;
use rustdrive_application::jobs::SingletonTask;
use rustdrive_application::ports::{DeletionScope, SingletonLock};
use rustdrive_application::retention::lock_deletions;
use rustdrive_application::usecases::keys::{KeyManager, ShredTarget};
use rustdrive_application::usecases::tree::{TrashPurge, delete_node};
use rustdrive_application::{AppError, ErrorCode};
use rustdrive_domain::{BlobId, Deletion, HoldTarget, Node, NodeId, SubjectId};
use tokio::task::JoinHandle;
use uuid::Uuid;

use holds_support::{Stack, stack};

/// The rows of `top`'s subtree: its nodes, their versions, and those versions' blobs.
async fn covered(s: &Stack, top: NodeId) -> Vec<String> {
    let sql = "SELECT row_to_json(x)::text FROM (
                   SELECT n.id, n.parent_id, n.path::text, v.id AS version, b.id AS blob,
                          b.refcount, b.state, b.wrapped_dek
                   FROM nodes t JOIN nodes n ON n.path <@ t.path
                   LEFT JOIN versions v ON v.tenant_id = n.tenant_id AND v.node_id = n.id
                   LEFT JOIN blobs b ON b.tenant_id = v.tenant_id AND b.id = v.blob_id
                   WHERE t.id = $1 ORDER BY n.id, v.id) x";
    sqlx::query_scalar(sql)
        .bind(top.as_uuid())
        .fetch_all(s.db.pool())
        .await
        .unwrap()
}

/// Waits until at most `most` nodes of `top` are left.
async fn down_to(s: &Stack, top: NodeId, most: i64) {
    tokio::time::timeout(Duration::from_secs(60), async {
        while s.nodes_left(top).await > most {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("the delete runs");
}

async fn purge(s: &Stack) {
    let (uow, clock) = (s.services.uow.clone(), s.clock.clone());
    let task = TrashPurge::new(uow, clock, Duration::from_hours(30 * 24));
    let lock = FakeSingletonLock::default();
    let mut guard = lock.try_acquire(task.name()).await.unwrap().unwrap();
    task.tick(guard.as_mut()).await.unwrap();
}

/// 10,000 nodes deleted 500 at a time, with the hold landing early, half way and late.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hold_placed_while_a_large_delete_runs_keeps_everything_that_is_left() {
    let Some(s) = stack().await else { return };
    let s = Arc::new(s);
    for (round, deleted) in [1, 5_000, 8_000].into_iter().enumerate() {
        let (big, total) = s.big_folder(&format!("big {round}"), 99, 100).await;
        assert_eq!((total, s.nodes_left(big).await), (10_000, 10_000));
        let deleting = {
            let s = s.clone();
            tokio::spawn(async move { delete_node(&s.services, &s.alice, big).await })
        };
        down_to(&s, big, total - deleted).await;

        let placed = s.hold(big).await;
        let kept = covered(&s, big).await;

        let refused = deleting.await.unwrap().unwrap_err();
        assert_eq!(refused.code(), ErrorCode::Retained, "{refused:?}");
        let left = s.nodes_left(big).await;
        eprintln!("round {round}: {left} of {total} nodes kept");
        assert!((1..total).contains(&left), "{left} of {total}");
        assert_eq!(placed.partly_deleted, vec![HoldTarget::Folder(big)]);
        s.clock.advance(Duration::from_hours(365 * 24));
        purge(&s).await;
        assert_eq!(covered(&s, big).await, kept, "nothing covered is gone");
        let orphans = "SELECT count(*) FROM nodes n WHERE parent_id IS NOT NULL
                       AND NOT EXISTS (SELECT 1 FROM nodes p WHERE p.id = n.parent_id)";
        assert_eq!(s.number(orphans).await, 0);
        s.assert_counted("after the delete").await;
        let refusals = i64::try_from(round).unwrap() + 1;
        assert_eq!(s.refusals("node.delete").await, refusals);

        s.lift(placed.hold.hold.id).await;
        delete_node(&s.services, &s.alice, big).await.unwrap();
        assert_eq!(s.nodes_left(big).await, 0, "once lifted, it finishes");
    }
}

/// The blob of `file`'s one version.
async fn blob_of(s: &Stack, file: &Node) -> BlobId {
    let id: Uuid = sqlx::query_scalar("SELECT blob_id FROM versions WHERE node_id = $1")
        .bind(file.id.as_uuid())
        .fetch_one(s.db.pool())
        .await
        .unwrap();
    BlobId::from_uuid(id)
}

fn shred(s: &Arc<Stack>, target: ShredTarget) -> JoinHandle<Result<(), AppError>> {
    let s = s.clone();
    tokio::spawn(async move {
        let manager = KeyManager::from_services(&s.services);
        manager
            .shred(s.tenant(), &SubjectId::new("keys"), target)
            .await
    })
}

/// Whether `file` can be read.
async fn readable(s: &Stack, file: &Node) -> bool {
    let contents = s.contents(file.id).await;
    assert_eq!(contents.len(), 1);
    match &contents[0] {
        Ok(content) => {
            assert_eq!(content, b"evidence");
            true
        }
        Err(err) => {
            assert_eq!(err.code(), ErrorCode::ContentDestroyed, "{err:?}");
            false
        }
    }
}

/// Shreds of one blob and of the tenant started together with the hold, each side first in half
/// of the rounds. Either the shred was over when the hold's answer came, or it was refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hold_placed_while_a_shred_runs_keeps_what_is_readable() {
    let Some(s) = stack().await else { return };
    let s = Arc::new(s);
    let (mut kept, mut gone) = (0, 0);
    for round in 0..40_u64 {
        let name = format!("evidence {round}");
        let file = s.upload(s.root, &name, b"evidence").await.unwrap();
        let target = if round % 2 == 0 {
            let version = file.current_version.unwrap();
            ShredTarget::Blob { version }
        } else {
            let confirm = s.tenant();
            ShredTarget::Tenant { confirm }
        };
        let lead = Duration::from_micros(500 * (round / 4));
        let (placed, shredding) = if round % 4 < 2 {
            let shredding = shred(&s, target);
            tokio::time::sleep(lead).await;
            (s.hold(file.id).await, shredding)
        } else {
            let holding = {
                let (s, id) = (s.clone(), file.id);
                tokio::spawn(async move { s.hold(id).await })
            };
            tokio::time::sleep(lead).await;
            let shredding = shred(&s, target);
            (holding.await.unwrap(), shredding)
        };
        let at_the_answer = readable(&s, &file).await;

        match shredding.await.unwrap() {
            Ok(()) => {
                gone += 1;
                assert!(!at_the_answer, "round {round}: destroyed under the hold");
            }
            Err(err) => {
                kept += 1;
                assert_eq!(err.code(), ErrorCode::Retained, "{err:?}");
                assert!(at_the_answer, "round {round}");
            }
        }
        assert_eq!(readable(&s, &file).await, at_the_answer);
        s.lift(placed.hold.hold.id).await;
    }
    eprintln!("{kept} shreds refused, {gone} before the hold");
    assert_eq!(kept + gone, 40);
}

/// Waits until a backend of this database waits for another one's lock.
async fn somebody_waits(s: &Stack) {
    let waiting = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database()
                   AND cardinality(pg_blocking_pids(pid)) > 0";
    for _ in 0..400 {
        if s.number(waiting).await > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("nothing waits");
}

/// Both orders forced: a hold waits for a shred in flight, and a shred that waited for a hold is
/// refused, because the gate's check is a statement after the lock's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hold_and_a_shred_wait_for_each_other() {
    let Some(s) = stack().await else { return };
    let s = Arc::new(s);
    let first = s.upload(s.root, "first", b"evidence").await.unwrap();

    let mut tx = s.services.uow.begin().await.unwrap();
    let lock = lock_deletions(tx.as_mut(), s.tenant()).await.unwrap();
    let blob = blob_of(&s, &first).await;
    let scope = DeletionScope::Blob(blob);
    lock.ensure_deletable(tx.as_mut(), scope, Deletion::Requested)
        .await
        .unwrap();
    tx.blobs().destroy(s.tenant(), blob).await.unwrap();
    let holding = {
        let (s, id) = (s.clone(), first.id);
        tokio::spawn(async move { s.hold(id).await })
    };
    somebody_waits(&s).await;
    assert!(!holding.is_finished(), "the hold waits for the shred");
    tx.commit().await.unwrap();
    let placed = holding.await.unwrap();
    assert!(!readable(&s, &first).await);
    s.lift(placed.hold.hold.id).await;

    let second = s.upload(s.root, "second", b"evidence").await.unwrap();
    for target in [
        ShredTarget::Blob {
            version: second.current_version.unwrap(),
        },
        ShredTarget::Tenant {
            confirm: s.tenant(),
        },
    ] {
        let mut tx = s.services.uow.begin().await.unwrap();
        let hold = rustdrive_domain::LegalHold {
            id: rustdrive_domain::HoldId::from_uuid(s.services.ids.next()),
            tenant: s.tenant(),
            name: "Case 7".into(),
            reason: "litigation".into(),
            placed_by: s.counsel.subject.clone(),
            placed_at: s.services.clock.now(),
            release: None,
        };
        tx.legal_holds().insert(&hold).await.unwrap();
        let shredding = shred(&s, target);
        somebody_waits(&s).await;
        let on = [HoldTarget::File(second.id)];
        tx.legal_holds()
            .add_targets(s.tenant(), hold.id, &on, &hold.placed_by, hold.placed_at)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let refused = shredding.await.unwrap().unwrap_err();
        assert_eq!(refused.code(), ErrorCode::Retained);
        assert!(readable(&s, &second).await);
        s.lift(hold.id).await;
    }
}
