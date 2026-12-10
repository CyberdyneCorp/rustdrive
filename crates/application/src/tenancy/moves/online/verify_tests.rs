//! The three verification passes of an online move on fakes (W2-VERIFY, tasks 4.1–4.3, L15),
//! with [`FakeMoveVerifier`](crate::fakes::move_verifier::FakeMoveVerifier) over the fake
//! mover's rows (a row's key is its text up to the first comma):
//!
//! - an incremental move walks pass 1 in chunks, checks pass 2 and pass 3 and finishes;
//! - pass 1 retries a chunk that differs while the source writes until it matches, aborts on
//!   one that keeps differing with the replication caught up (a wrong filter) and on a table
//!   missing on the destination, on an event up to `verified_seq` not `moved_in`, and on a
//!   replication failure while it is still walking;
//! - pass 2 fails naming the table for an applied row altered on the destination, for an
//!   event above `verified_seq` not `moved_in`, and for a late event at or below it;
//! - a change suppressed on the destination passes pass 2 and fails pass 3, which records the
//!   table, counts the mismatch and holds the source rows past the retention (the departed
//!   purge skips them, a new move is refused) until an operator releases them;
//! - pass 3 records `incomplete` when its snapshot is gone or its time ran out;
//! - a move verified in full runs neither pass 1 nor pass 3.

use std::time::Duration;

use rustdrive_domain::shard::ShardId;
use serde_json::Value;

use super::super::machine::Progress;
use super::super::tests::{TABLES, s0, s1};
use super::super::{MoveSettings, TenantMoves};
use super::POST_VERIFY;
use super::Replication;
use super::tests::{Online, online_settings};
use crate::ErrorCode;
use crate::fakes::FakeSingletonLock;
use crate::fakes::move_verifier::{VerifierOp, row_key};
use crate::jobs::SingletonTask;
use crate::ports::Clock as _;
use crate::ports::SingletonLock;
use crate::ports::tenant_moves::{MoveStep, TenantMove, VerifyMode};
use crate::ports::tenant_replicator::{AppliedOp, Lsn, ReplicatedMove, ReplicationProgress};
use crate::tenancy::departed_purge::DepartedPurge;

/// A tenant too large for the full check under the fence, verified in chunks of one row.
fn incremental() -> Online {
    let mut settings: MoveSettings = online_settings();
    settings.online.verify_chunk_rows = 1;
    let online = Online::with(settings);
    online.world.shards.lock().rows = 1_000_000;
    online
}

impl Online {
    async fn started_incremental(&self) -> TenantMove {
        let started = self.start().await;
        assert_eq!(started.verify_mode, VerifyMode::Incremental);
        started
    }

    /// `m` claimed by node `a` and stepped to `target`.
    async fn at(&self, m: &TenantMove, target: MoveStep) -> TenantMove {
        self.claimed_at(&self.node("a"), m, target).await
    }

    /// One step of `m` by node `a`: the move as recorded or deferred.
    async fn one_step(&self, m: &TenantMove) -> TenantMove {
        match self.node("a").step(m).await.unwrap() {
            Progress::Continue(next) | Progress::Rest(next) => next,
            other => panic!("unexpected {other:?}"),
        }
    }

    /// Node `a` drives `m` until it rests, aborts or finishes.
    async fn drive(&self, m: &TenantMove) -> TenantMove {
        self.node("a").drive(Some(m.id)).await.unwrap().unwrap()
    }

    /// The source writes `rows` of `table` (not applied on the destination yet).
    fn write_source(&self, table: &str, rows: &[&str]) {
        self.mover.seed(&s0(), self.world.tenant, table, rows);
    }

    /// The destination holds `rows` of `table`, as the apply (or someone else) left them.
    fn write_destination(&self, table: &str, rows: &[&str]) {
        self.mover.seed(&s1(), self.world.tenant, table, rows);
    }

    fn rows(&self, shard: &ShardId, table: &str) -> Vec<String> {
        self.mover.rows(shard, self.world.tenant, table)
    }
}

fn post_verify(m: &TenantMove) -> Value {
    m.verification.as_ref().unwrap()["post_verify"].clone()
}

// ---------------------------------------------------------------------------------------------
// The whole incremental move
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn an_incremental_move_runs_the_three_passes_and_finishes() {
    let online = incremental();
    let started = online.started_incremental().await;
    let rested = online.finish(&online.node("a"), &started).await;
    assert_eq!(rested.step, MoveStep::CleanupPending, "{:?}", rested.error);

    let pass1 = Replication::of(&rested).pass1;
    assert!(pass1.walked());
    // Two rows per table in chunks of one: two full chunks and the empty last one.
    assert_eq!(pass1.chunks, 3 * TABLES.len() as u64);
    assert_eq!(pass1.unresolved, Vec::new());
    assert_eq!(pass1.audit_seq, Some(2), "the source's audit head");
    assert_eq!(pass1.verified_seq, Some(2), "the last event compared");

    let report = rested.verification.clone().unwrap();
    assert_eq!(report["mode"], "incremental");
    assert_eq!(report["pass2"]["rechecked_chunks"], 0);
    assert_eq!(report["pass2"]["not_moved_in"], 0);
    let post = post_verify(&rested);
    assert_eq!(post["result"], "matched");
    assert_eq!(post["source_held"], false);
    assert!(post["snapshot"].is_string());
    assert!(online.world.verifier.held().is_empty(), "snapshot released");
    online.world.assert_moved().await;
    online.assert_no_replication(&rested);

    online
        .world
        .clock
        .advance(online.moves.settings().source_retention);
    let done = online.drive(&rested).await;
    assert_eq!(done.step, MoveStep::Done);
}

#[tokio::test]
async fn the_snapshot_is_exported_before_the_destination_becomes_active() {
    let online = incremental();
    let started = online.started_incremental().await;
    let at = online.at(&started, MoveStep::CuttingOver).await;
    let exported = online.one_step(&at).await;
    assert_eq!(exported.step, MoveStep::CuttingOver, "recorded first");
    assert!(Replication::of(&exported).snapshot.is_some());
    assert_eq!(
        online.world.placement().await.shard,
        s0(),
        "not cut over yet"
    );
    // The step runs again and cuts over without exporting another snapshot.
    let post = online.one_step(&exported).await;
    assert_eq!(post.step, MoveStep::PostVerifying);
    assert_eq!(
        Replication::of(&post).snapshot,
        Replication::of(&exported).snapshot
    );
    let exports = online.world.verifier.calls();
    let exports = exports.iter().filter(|c| **c == VerifierOp::ExportSnapshot);
    assert_eq!(exports.count(), 1);
}

// ---------------------------------------------------------------------------------------------
// Pass 1 (task 4.1)
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn pass_1_retries_a_chunk_written_meanwhile_until_it_matches() {
    let online = incremental();
    let started = online.started_incremental().await;
    let mut m = online.at(&started, MoveStep::CatchingUp).await;
    // The tenant writes on the source; the apply has not brought it over yet.
    online.write_source("nodes", &["nodes-1,changed", "nodes-2"]);
    while !Replication::of(&m).pass1.walked() {
        m = online.one_step(&m).await;
    }
    let unresolved = Replication::of(&m).pass1.unresolved;
    assert_eq!(unresolved.len(), 1, "{unresolved:?}");
    assert_eq!(unresolved[0].table, "nodes");

    // The apply catches up: the next comparison matches and the move goes on.
    online.replicate(&m);
    let m = online.one_step(&m).await;
    assert_eq!(Replication::of(&m).pass1.unresolved, Vec::new());
    let next = online.one_step(&m).await;
    assert_eq!(next.step, MoveStep::Quiescing, "{:?}", next.error);
}

#[tokio::test]
async fn pass_1_aborts_on_a_chunk_that_keeps_differing_with_the_replication_caught_up() {
    let online = incremental();
    let started = online.started_incremental().await;
    let mut m = online.at(&started, MoveStep::CatchingUp).await;
    // A wrong filter: one row never reaches the destination.
    online.write_destination("nodes", &["nodes-1"]);
    while !Replication::of(&m).pass1.walked() {
        m = online.one_step(&m).await;
    }
    let m = online.one_step(&m).await;
    assert_eq!(Replication::of(&m).pass1.unresolved[0].settled, 2);
    let deferred = online.one_step(&m).await;
    assert_eq!(deferred.step, MoveStep::CatchingUp, "never fenced");
    assert!(deferred.fenced_at.is_none());

    online.pass_recheck();
    let aborting = online.drive(&deferred).await;
    assert_eq!(aborting.step, MoveStep::Aborted);
    let error = aborting.error.unwrap();
    assert!(
        error.contains("verification pass 1: nodes differ"),
        "{error}"
    );
    online.world.assert_back_on_source().await;
}

#[tokio::test]
async fn pass_1_aborts_on_a_table_missing_on_the_destination() {
    let online = incremental();
    let started = online.started_incremental().await;
    let m = online.at(&started, MoveStep::CatchingUp).await;
    online.world.verifier.drop_table(&s1(), "events");
    let aborted = online.drive(&m).await;
    assert_eq!(aborted.step, MoveStep::Aborted);
    let error = aborted.error.unwrap();
    assert!(error.contains("\"events\" does not exist"), "{error}");
    online.world.assert_back_on_source().await;
}

#[tokio::test]
async fn pass_1_resumes_where_another_node_left_it() {
    let online = incremental();
    let rows: Vec<String> = (10..40).map(|n| format!("nodes-{n}")).collect();
    let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
    online.write_source("nodes", &rows);
    let started = online.started_incremental().await;
    let m = online.at(&started, MoveStep::CatchingUp).await;
    let first = online.one_step(&m).await;
    let pass1 = Replication::of(&first).pass1;
    assert!(pass1.started && !pass1.walked());
    let walked_by_a = pass1.chunks;

    // Node a dies; b claims the move once the lease expired and continues the walk.
    let b = online.node("b");
    let m = online.later(&b, &first, Duration::from_secs(120)).await;
    let rested = online.finish(&b, &m).await;
    assert_eq!(rested.step, MoveStep::CleanupPending);
    let pass1 = Replication::of(&rested).pass1;
    // 30 rows of nodes in 31 chunks, two rows elsewhere in three chunks each.
    assert_eq!(pass1.chunks, 31 + 3 * (TABLES.len() as u64 - 1));
    assert!(walked_by_a > 0 && walked_by_a < pass1.chunks);
}

#[tokio::test]
async fn a_replication_failure_aborts_while_pass_1_is_still_walking() {
    let healthy = super::tests::healthy();
    let limit = healthy.max_retained_wal_bytes.unwrap();
    let failures = [
        (
            "max_retained_wal_fraction",
            ReplicationProgress {
                retained_wal_bytes: limit,
                ..healthy.clone()
            },
        ),
        (
            "apply errors",
            ReplicationProgress {
                apply_errors: 1,
                ..healthy.clone()
            },
        ),
    ];
    for (expected, progress) in failures {
        let online = incremental();
        let rows: Vec<String> = (10..80).map(|n| format!("nodes-{n}")).collect();
        let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
        online.write_source("nodes", &rows);
        let started = online.started_incremental().await;
        let m = online.at(&started, MoveStep::CatchingUp).await;
        let walking = online.one_step(&m).await;
        assert!(!Replication::of(&walking).pass1.walked(), "{expected}");

        online.world.replicator.report(progress);
        let aborted = online.drive(&walking).await;
        assert_eq!(aborted.step, MoveStep::Aborted, "{expected}");
        let error = aborted.error.clone().unwrap_or_default();
        assert!(error.contains(expected), "{expected}: {error}");
        let chunks = Replication::of(&aborted).pass1.chunks;
        assert_eq!(
            chunks,
            Replication::of(&walking).pass1.chunks,
            "no chunk walked"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Pass 2 (task 4.2)
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn an_applied_row_altered_on_the_destination_fails_pass_2_naming_the_table() {
    let online = incremental();
    let started = online.started_incremental().await;
    let m = online.at(&started, MoveStep::Quiescing).await;
    // The source changes a row; the apply brings it over and logs its key...
    online.write_source("nodes", &["nodes-1,new", "nodes-2"]);
    online.write_destination("nodes", &["nodes-1,new", "nodes-2"]);
    let rm = ReplicatedMove::of(&m);
    let key = row_key("nodes-1");
    online
        .world
        .replicator
        .apply(&rm, "nodes", key, AppliedOp::Update);
    // ...then someone alters it on the destination, behind the apply's back.
    online.write_destination("nodes", &["nodes-1,tampered", "nodes-2"]);

    let aborted = online.drive(&m).await;
    assert_eq!(aborted.step, MoveStep::Aborted);
    assert_eq!(aborted.error.as_deref(), Some("verification failed: nodes"));
    let report = aborted.verification.unwrap();
    assert_eq!(report["pass2"]["applied_rows"], 1);
    online.world.assert_back_on_source().await;
}

#[tokio::test]
async fn an_event_above_verified_seq_not_moved_in_fails_pass_2() {
    let online = incremental();
    let started = online.started_incremental().await;
    let m = online.at(&started, MoveStep::Quiescing).await;
    let tenant = online.world.tenant;
    online.world.verifier.set_not_moved_in(&s1(), tenant, &[42]);
    let aborted = online.drive(&m).await;
    assert_eq!(aborted.step, MoveStep::Aborted);
    let error = aborted.error.unwrap();
    assert!(
        error.contains("events (1 above seq 2 not moved_in)"),
        "{error}"
    );
}

#[tokio::test]
async fn an_event_at_or_below_verified_seq_not_moved_in_fails_pass_1() {
    let online = incremental();
    let started = online.started_incremental().await;
    let m = online.at(&started, MoveStep::CatchingUp).await;
    online
        .world
        .verifier
        .set_not_moved_in(&s1(), online.world.tenant, &[1]);
    let aborted = online.drive(&m).await;
    assert_eq!(aborted.step, MoveStep::Aborted);
    let error = aborted.error.unwrap();
    assert!(
        error.contains("verification pass 1: 1 replicated events up to seq 2 are not moved_in"),
        "{error}"
    );
}

/// An event numbered at or below `verified_seq` that commits after pass 1 checked its range
/// (sequence order is not commit order) and arrives without `moved_in`: pass 2 checks it
/// through `move_applied_keys`.
#[tokio::test]
async fn a_late_event_at_or_below_verified_seq_not_moved_in_fails_pass_2() {
    let online = incremental();
    let started = online.started_incremental().await;
    let m = online.at(&started, MoveStep::Quiescing).await;
    assert_eq!(Replication::of(&m).pass1.verified_seq, Some(2));
    let tenant = online.world.tenant;
    // Event 1 commits late; the apply brings it over without moved_in.
    online.write_source("events", &["events-1,late", "events-2"]);
    online.write_destination("events", &["events-1,late", "events-2"]);
    let rm = ReplicatedMove::of(&m);
    let key = row_key("events-1");
    online
        .world
        .replicator
        .apply(&rm, "events", key, AppliedOp::Insert);
    online.world.verifier.set_not_moved_in(&s1(), tenant, &[1]);

    let aborted = online.drive(&m).await;
    assert_eq!(aborted.step, MoveStep::Aborted);
    let error = aborted.error.unwrap();
    assert!(
        error.contains("events (1 above seq 0 not moved_in)"),
        "{error}"
    );
    let report = aborted.verification.unwrap();
    assert_eq!(report["pass2"]["moved_in_after"], 0);
}

/// Walks pass 1 of `m` while the destination is behind the source (a change not applied
/// yet): the chunk of `nodes` stays unresolved, unsettled, and the move may fence.
async fn behind_at_the_fence(online: &Online, m: TenantMove) -> TenantMove {
    let rm = ReplicatedMove::of(&m);
    online.write_source("nodes", &["nodes-1,changed", "nodes-2"]);
    online.world.replicator.write(&rm);
    online.world.replicator.stall(true);
    online.world.verifier.set_position(Lsn(0x100));
    let mut m = m;
    while !Replication::of(&m).pass1.walked() {
        m = online.one_step(&m).await;
    }
    let m = online.one_step(&m).await;
    let unresolved = Replication::of(&m).pass1.unresolved;
    assert_eq!((unresolved.len(), unresolved[0].settled), (1, 0));
    online.world.replicator.stall(false);
    m
}

#[tokio::test]
async fn a_chunk_still_unresolved_at_the_fence_is_compared_again_under_it() {
    let online = incremental();
    let started = online.started_incremental().await;
    let m = online.at(&started, MoveStep::CatchingUp).await;
    let m = behind_at_the_fence(&online, m).await;
    let fenced = online.one_step(&m).await;
    assert_eq!(
        fenced.step,
        MoveStep::Quiescing,
        "not held back: the lag explains it"
    );
    // Applied before the fence: the comparison under it matches.
    online.write_destination("nodes", &["nodes-1,changed", "nodes-2"]);
    let rested = online.drive(&fenced).await;
    assert_eq!(rested.step, MoveStep::CleanupPending, "{:?}", rested.error);
    assert_eq!(rested.verification.unwrap()["pass2"]["rechecked_chunks"], 1);

    // Never applied: the comparison under the fence fails naming the table.
    let online = incremental();
    let started = online.started_incremental().await;
    let m = online.at(&started, MoveStep::CatchingUp).await;
    let m = behind_at_the_fence(&online, m).await;
    let aborted = online.drive(&m).await;
    assert_eq!(aborted.step, MoveStep::Aborted);
    assert_eq!(aborted.error.as_deref(), Some("verification failed: nodes"));
}

// ---------------------------------------------------------------------------------------------
// Pass 3 (task 4.3)
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_change_suppressed_on_the_destination_fails_pass_3_and_holds_the_source() {
    let recorder = Box::leak(Box::new(
        metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder(),
    ));
    let metrics = recorder.handle();
    let _guard = metrics::set_default_local_recorder(recorder);
    let online = incremental();
    let started = online.started_incremental().await;
    let m = online.at(&started, MoveStep::Quiescing).await;
    // The source changes a row; the destination never applies it and logs no key.
    online.write_source("nodes", &["nodes-1", "nodes-2,lost"]);

    let rested = online.drive(&m).await;
    assert_eq!(rested.step, MoveStep::CleanupPending, "pass 2 passed");
    let post = post_verify(&rested);
    assert_eq!(post["result"], "mismatch");
    assert_eq!(post["tables"], serde_json::json!(["nodes"]));
    assert_eq!(post["source_held"], true);
    assert!(super::source_held(&rested));
    let counted: Vec<String> = metrics
        .render()
        .lines()
        .filter(|l| l.starts_with(POST_VERIFY))
        .map(str::to_owned)
        .collect();
    assert_eq!(counted, [format!("{POST_VERIFY}{{result=\"mismatch\"}} 1")]);

    assert_source_held(&online, &rested).await;
    release_and_purge(&online, &rested).await;
}

/// Past the retention the held move does not finish, the departed purge keeps the source
/// rows, and a new move of the tenant is refused.
async fn assert_source_held(online: &Online, rested: &TenantMove) {
    let retention = online.moves.settings().source_retention;
    online
        .world
        .clock
        .advance(retention + Duration::from_hours(1));
    // The shard's departure (at cut-over) starts the purge's retention: past it, only the
    // hold keeps the rows.
    online
        .world
        .mover
        .pass_time(retention + Duration::from_hours(1));
    let still = online.drive(rested).await;
    assert_eq!(still.step, MoveStep::CleanupPending);
    assert!(
        still
            .run_after
            .is_some_and(|at| at > online.world.clock.now())
    );

    let purge = purge_task(online);
    let lock = FakeSingletonLock::default();
    let mut guard = lock.try_acquire(purge.name()).await.unwrap().unwrap();
    purge.tick(guard.as_mut()).await.unwrap();
    assert_eq!(online.rows(&s0(), "nodes"), ["nodes-1", "nodes-2,lost"]);

    let request = super::tests::request(rustdrive_domain::shard::MoveModeRequest::Online);
    let to = s1();
    let again = online
        .moves
        .start_with(&online.world.org, &to, &request, "op");
    let err = again.await.unwrap_err();
    assert!(err.is(ErrorCode::Conflict), "{err}");
    assert!(err.detail().contains("move-release-source"), "{err}");
}

/// After the release the move finishes and the purge deletes the source rows.
async fn release_and_purge(online: &Online, rested: &TenantMove) {
    let moves: &TenantMoves = &online.moves;
    let released = moves.release_source(&online.world.org, "op").await.unwrap();
    assert_eq!(post_verify(&released)["released_by"], "op");
    assert!(!super::source_held(&released));
    let again = moves.release_source(&online.world.org, "op").await;
    assert!(again.unwrap_err().is(ErrorCode::Conflict));
    let done = online.drive(rested).await;
    assert_eq!(done.step, MoveStep::Done);

    let purge = purge_task(online);
    let lock = FakeSingletonLock::default();
    let mut guard = lock.try_acquire(purge.name()).await.unwrap().unwrap();
    purge.tick(guard.as_mut()).await.unwrap();
    assert_eq!(online.rows(&s0(), "nodes"), Vec::<String>::new());
}

fn purge_task(online: &Online) -> DepartedPurge {
    DepartedPurge::new(online.world.mover.clone(), s0(), 100)
        .holding_sources(online.world.store.clone())
}

#[tokio::test]
async fn pass_3_records_incomplete_when_its_snapshot_is_gone() {
    let online = incremental();
    let started = online.started_incremental().await;
    let m = online.at(&started, MoveStep::PostVerifying).await;
    // The node holding the snapshot stopped.
    online.world.verifier.drop_snapshots();
    let rested = online.one_step(&m).await;
    assert_eq!(rested.step, MoveStep::CleanupPending);
    let post = post_verify(&rested);
    assert_eq!(post["result"], "incomplete");
    assert!(post["reason"].as_str().unwrap().contains("no longer held"));
    assert!(!super::source_held(&rested), "nothing found to hold for");
    online.assert_no_replication(&rested);
}

#[tokio::test]
async fn pass_3_records_incomplete_past_its_timeout() {
    let online = incremental();
    let started = online.started_incremental().await;
    let m = online.at(&started, MoveStep::PostVerifying).await;
    let timeout = online.moves.settings().online.post_verify_timeout;
    let m = online.later(&online.node("a"), &m, timeout).await;
    let rested = online.one_step(&m).await;
    let post = post_verify(&rested);
    assert_eq!(post["result"], "incomplete");
    let reason = post["reason"].as_str().unwrap();
    assert!(reason.contains("post_verify_timeout_seconds"), "{reason}");
    assert!(online.world.verifier.held().is_empty(), "released");
}

#[tokio::test]
async fn a_move_verified_in_full_runs_neither_pass_1_nor_pass_3() {
    let online = Online::new();
    let started = online.start().await;
    assert_eq!(started.verify_mode, VerifyMode::Full, "a small tenant");
    let rested = online.finish(&online.node("a"), &started).await;
    assert_eq!(rested.step, MoveStep::CleanupPending);
    let report = rested.verification.clone().unwrap();
    assert_eq!(report["mode"], "full");
    assert!(report["tables"][0]["digest"].is_string(), "the checksum");
    assert_eq!(post_verify(&rested)["result"], "skipped");
    assert_eq!(online.world.verifier.calls(), Vec::new());
    assert!(!Replication::of(&rested).pass1.started);
}
