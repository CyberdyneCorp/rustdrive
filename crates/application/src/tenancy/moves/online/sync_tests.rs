//! A table sync that a worker error stopped (L10, found by the subscriber-kill chaos scenario,
//! task 8.4): on fakes, `syncing` restarts it (the stale table-sync slots dropped, the
//! subscription enabled), the retried errors never fail the move later, and a sync that keeps
//! stopping, or a stopped one with another failure, aborts. A restart while a stopped
//! worker's walsender still holds a slot is not counted, and a copied table whose table-sync
//! slot stays gone aborts the move instead of leaving it waiting.

use super::super::tests::s0;
use super::Replication;
use std::time::Duration;

use super::sync::{MAX_SYNC_RESTARTS, SLOTLESS_MIN_GRACE, SLOTLESS_RECHECKS, slotless_grace};
use super::tests::{GIB, Online, healthy};
use crate::fakes::tenant_replicator::FIRST_RELID;
use crate::ports::tenant_moves::{MoveStep, TenantMove};
use crate::ports::tenant_replicator::{ReplicatedMove, ReplicationProgress, SyncState};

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

/// `m` rechecked by node `a`.
async fn recheck(online: &Online, m: &TenantMove) -> TenantMove {
    online.pass_recheck();
    online.node("a").drive(Some(m.id)).await.unwrap().unwrap()
}

/// A table-sync worker of `m` fails on its own slot left on the source, still held by the
/// previous worker's walsender (`held`) or idle; the move is rechecked.
async fn stop_sync_on(online: &Online, m: &TenantMove, held: bool) -> TenantMove {
    let rm = ReplicatedMove::of(m);
    online
        .world
        .replicator
        .hold_sync_slot(&rm, FIRST_RELID, held);
    online.world.replicator.stop_sync(&rm);
    recheck(online, m).await
}

/// A table-sync worker of `m` fails on its own idle slot left on the source.
async fn stop_sync(online: &Online, m: &TenantMove) -> TenantMove {
    stop_sync_on(online, m, false).await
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
    assert_eq!(Replication::of(&restarted).sync_restarts, 1);

    // The retried error stays counted on the destination: it fails no later step.
    let rested = online.finish(&online.node("b"), &restarted).await;
    assert_eq!(rested.step, MoveStep::CleanupPending, "{:?}", rested.error);
    assert_eq!(Replication::of(&rested).excused_sync_errors, 1);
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

/// Review of task 8.4: a subscriber lost without a TCP reset leaves the stopped worker's
/// walsender holding its slot until `wal_sender_timeout`, so every new worker stops on the
/// active slot. Those restarts are not counted, and the first one after the walsender exits
/// drops the slot.
#[tokio::test]
async fn a_restart_while_the_old_walsender_holds_the_slot_is_not_counted() {
    let online = Online::new();
    let mut m = syncing(&online).await;
    for attempt in 0..2 * MAX_SYNC_RESTARTS {
        m = stop_sync_on(&online, &m, true).await;
        assert_eq!(
            m.step,
            MoveStep::Syncing,
            "attempt {attempt}: {:?}",
            m.error
        );
        assert_eq!(Replication::of(&m).sync_restarts, 0, "attempt {attempt}");
        assert!(online.subscription_enabled(&m).await);
        assert_eq!(sync_slots_on_source(&online), 1, "a held slot stays");
    }

    let released = stop_sync_on(&online, &m, false).await;

    assert_eq!(released.step, MoveStep::Syncing);
    assert_eq!(Replication::of(&released).sync_restarts, 1);
    assert_eq!(sync_slots_on_source(&online), 0, "dropped once idle");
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

/// Review of task 8.4: PostgreSQL commits a stopped worker's disable before its error count
/// reaches the statistics, so the count can grow after the restart read it. That late error
/// fails nothing; the count when every table is `ready` is excused, and an error beyond it
/// still aborts a later step.
#[tokio::test]
async fn a_late_sync_error_count_is_excused_and_a_later_error_aborts() {
    let online = Online::new();
    let m = syncing(&online).await;
    let restarted = stop_sync(&online, &m).await;
    assert_eq!(restarted.step, MoveStep::Syncing);

    online.world.replicator.report(ReplicationProgress {
        sync_errors: 2,
        ..healthy()
    });
    let still = recheck(&online, &restarted).await;
    assert_eq!(still.step, MoveStep::Syncing, "{:?}", still.error);

    online.replicate(&still);
    online.pass_recheck();
    let node = online.node("a");
    let caught_up = online.claimed_at(&node, &still, MoveStep::CatchingUp).await;
    assert_eq!(Replication::of(&caught_up).excused_sync_errors, 2);
    online.world.replicator.report(ReplicationProgress {
        sync_errors: 3,
        ..healthy()
    });
    let aborted = online.finish(&node, &caught_up).await;

    assert_eq!(aborted.step, MoveStep::Aborted);
    let error = aborted.error.unwrap_or_default();
    assert!(error.contains("1 sync errors"), "{error}");
}

/// Review of task 8.4: a copied table whose table-sync slot is gone (the subscriber crashed
/// after its worker dropped the slot, before `syncdone` committed) never resumes and counts
/// no error. The move aborts once the gap lasted [`slotless_grace`] instead of waiting for
/// `max_sync_hours`, and not before: with the default 5 s recheck it outlives
/// [`SLOTLESS_RECHECKS`] rechecks (18 s), which aborted it before the grace had a floor.
#[tokio::test]
async fn a_copied_table_without_its_sync_slot_aborts_after_the_grace() {
    let online = Online::new();
    let m = syncing(&online).await;
    let rm = ReplicatedMove::of(&m);
    online
        .world
        .replicator
        .sync_table(&rm, FIRST_RELID, SyncState::Finished);
    let recheck_every = online.moves.settings().online.recheck + Duration::from_secs(1);
    let grace = slotless_grace(online.moves.settings().online.recheck);
    let rechecks = u32::try_from(grace.as_secs().div_ceil(recheck_every.as_secs())).unwrap();
    assert!(
        rechecks > SLOTLESS_RECHECKS,
        "the floor outlasts {SLOTLESS_RECHECKS} rechecks"
    );

    let mut seen = recheck(&online, &m).await;
    assert_eq!(seen.step, MoveStep::Syncing);
    assert!(Replication::of(&seen).slotless_since.is_some());
    for _ in 1..rechecks {
        seen = recheck(&online, &seen).await;
        assert_eq!(seen.step, MoveStep::Syncing, "{:?}", seen.error);
    }
    let aborted = recheck(&online, &seen).await;

    assert_eq!(aborted.step, MoveStep::Aborted);
    let error = aborted.error.clone().unwrap_or_default();
    assert!(error.contains("gone on the source"), "{error}");
    online.assert_no_replication(&aborted);
}

/// A worker that finishes normally drops its slot just before `syncdone` commits: a table
/// seen copied without its slot once, then past the copy, never aborts the move; nor does a
/// copied table whose slot is still there.
#[tokio::test]
async fn a_copied_table_that_loses_its_slot_only_briefly_goes_on() {
    let online = Online::new();
    let m = syncing(&online).await;
    let rm = ReplicatedMove::of(&m);
    let replicator = &online.world.replicator;
    replicator.sync_table(&rm, FIRST_RELID, SyncState::Finished);
    let seen = recheck(&online, &m).await;
    assert!(Replication::of(&seen).slotless_since.is_some());

    replicator.sync_table(&rm, FIRST_RELID, SyncState::Sync);
    let cleared = recheck(&online, &seen).await;
    assert_eq!(cleared.step, MoveStep::Syncing);
    assert_eq!(Replication::of(&cleared).slotless_since, None);

    replicator.hold_sync_slot(&rm, FIRST_RELID + 1, false);
    replicator.sync_table(&rm, FIRST_RELID + 1, SyncState::Finished);
    let mut kept = cleared;
    for _ in 0..=SLOTLESS_RECHECKS {
        kept = recheck(&online, &kept).await;
        assert_eq!(kept.step, MoveStep::Syncing, "{:?}", kept.error);
        assert_eq!(Replication::of(&kept).slotless_since, None);
    }
}

/// CI of task 8.4: a mover resumed right after another died rechecks at once, and the 300 ms
/// recheck of the integration tests made `recheck × 3` round to 0 s, so a gap seen twice
/// within a second aborted the move. The grace never falls below [`SLOTLESS_MIN_GRACE`].
#[test]
fn the_slotless_grace_has_a_floor_however_short_the_recheck() {
    assert_eq!(
        slotless_grace(Duration::from_millis(300)),
        SLOTLESS_MIN_GRACE
    );
    assert_eq!(slotless_grace(Duration::ZERO), SLOTLESS_MIN_GRACE);
    assert_eq!(
        slotless_grace(Duration::from_secs(20)),
        Duration::from_secs(20) * SLOTLESS_RECHECKS
    );
}
