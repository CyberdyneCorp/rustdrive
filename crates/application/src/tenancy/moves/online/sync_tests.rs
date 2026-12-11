//! A table sync that a worker error stopped (L10, found by the subscriber-kill chaos scenario,
//! task 8.4): on fakes, `syncing` restarts it (the stale table-sync slots dropped, the
//! subscription enabled), the retried errors never fail the move later, and a sync that keeps
//! stopping, or a stopped one with another failure, aborts.

use super::super::tests::s0;
use super::Replication;
use super::sync::MAX_SYNC_RESTARTS;
use super::tests::{GIB, Online, healthy};
use crate::ports::tenant_moves::{MoveStep, TenantMove};
use crate::ports::tenant_replicator::{ReplicatedMove, ReplicationProgress};

/// `m` started and deferred in `syncing`, its tables not copied yet.
async fn syncing(online: &Online) -> TenantMove {
    let started = online.start().await;
    let m = online
        .node("a")
        .drive(Some(started.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(m.step, MoveStep::Syncing);
    m
}

/// A table-sync worker of `m` fails on its own slot left on the source; the move is rechecked.
async fn stop_sync(online: &Online, m: &TenantMove) -> TenantMove {
    let rm = ReplicatedMove::of(m);
    online.world.replicator.leave_sync_slot(&rm, 16_500);
    online.world.replicator.stop_sync(&rm);
    online.pass_recheck();
    online.node("a").drive(Some(m.id)).await.unwrap().unwrap()
}

fn sync_slots_on_source(online: &Online) -> usize {
    let slots = online.world.replicator.objects(&s0());
    slots.iter().filter(|o| o.contains("_sync_")).count()
}

#[tokio::test]
async fn a_stopped_table_sync_is_restarted_and_the_move_cuts_over() {
    let online = Online::new();
    let m = syncing(&online).await;

    let restarted = stop_sync(&online, &m).await;

    assert_eq!(restarted.step, MoveStep::Syncing, "{:?}", restarted.error);
    assert!(online.subscription_enabled(&restarted).await);
    assert_eq!(sync_slots_on_source(&online), 0, "the stale slot dropped");
    let state = Replication::of(&restarted);
    assert_eq!(state.sync_restarts, 1);
    assert_eq!(state.excused_sync_errors, 1);

    // The retried error stays counted on the destination: it fails no later step.
    let rested = online.finish(&online.node("b"), &restarted).await;
    assert_eq!(rested.step, MoveStep::CleanupPending, "{:?}", rested.error);
    online.world.assert_moved().await;
    online.assert_no_replication(&rested);
}

#[tokio::test]
async fn a_table_sync_that_keeps_stopping_aborts_after_the_restarts() {
    let online = Online::new();
    let mut m = syncing(&online).await;
    for restart in 1..=MAX_SYNC_RESTARTS {
        m = stop_sync(&online, &m).await;
        assert_eq!(m.step, MoveStep::Syncing, "restart {restart}");
        assert_eq!(Replication::of(&m).sync_restarts, restart);
    }

    let aborted = stop_sync(&online, &m).await;

    assert_eq!(aborted.step, MoveStep::Aborted);
    let error = aborted.error.clone().unwrap_or_default();
    assert!(error.contains("restarts"), "{error}");
    online.world.assert_back_on_source().await;
    online.assert_no_replication(&aborted);
}

#[tokio::test]
async fn a_stopped_sync_with_another_failure_aborts_without_a_restart() {
    let failures = [
        (
            "apply errors",
            ReplicationProgress {
                apply_errors: 1,
                ..healthy()
            },
        ),
        (
            "invalidated",
            ReplicationProgress {
                slot_lost: true,
                ..healthy()
            },
        ),
        (
            "max_retained_wal_fraction",
            ReplicationProgress {
                retained_wal_bytes: GIB / 2,
                ..healthy()
            },
        ),
    ];
    for (expected, progress) in failures {
        let online = Online::new();
        let m = syncing(&online).await;
        online.world.replicator.report(progress);

        let aborted = stop_sync(&online, &m).await;

        assert_eq!(aborted.step, MoveStep::Aborted, "{expected}");
        let error = aborted.error.clone().unwrap_or_default();
        assert!(error.contains(expected), "{expected}: {error}");
        assert_eq!(Replication::of(&aborted).sync_restarts, 0, "{expected}");
    }
}

#[tokio::test]
async fn a_sync_error_after_the_restart_still_aborts() {
    let online = Online::new();
    let m = syncing(&online).await;
    let restarted = stop_sync(&online, &m).await;
    assert_eq!(restarted.step, MoveStep::Syncing);

    // A new error the subscription did not stop on: one more than the restart excused.
    online.world.replicator.report(ReplicationProgress {
        sync_errors: 2,
        ..healthy()
    });
    online.pass_recheck();
    let aborted = online.node("a").drive(Some(m.id)).await.unwrap().unwrap();

    assert_eq!(aborted.step, MoveStep::Aborted);
    assert!(aborted.error.unwrap_or_default().contains("1 sync errors"));
}
