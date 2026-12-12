//! The online steps on fakes (W2-ONLINE, tasks 3.1–3.5), with [`FakeTenantReplicator`]: the
//! replication is scripted (tables `ready`, lag, errors) and the replicated rows are seeded on
//! the destination by the test, as the subscription would apply them.
//!
//! - An online move runs every step to `cleanup_pending` and leaves no replication object.
//! - A mover killed after or inside each online step is resumed by another node.
//! - An abort in each step before `cutting_over` tears the replication down, purges the
//!   destination, resumes claims and leaves the source `active`.
//! - A lag over either threshold never fences; a running job delays the fence without fencing;
//!   a fence lock never granted retries without fencing, then aborts.
//! - A fence over `max_fence` unfences (writes accepted again, subscription enabled) and
//!   retries; the last attempt aborts.
//! - `auto` falls back to fenced when the probe fails and refuses when the fenced estimate is
//!   over budget; `online` refuses naming the prerequisites; a second online move from the
//!   same source waits for the first.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_domain::shard::{
    MoveModeRequest, PlacementEpoch, PlacementState, Residency, ShardId, VerifyMode,
};
use rustdrive_domain::{TenantId, Timestamp};

use super::super::machine::{FENCE_ATTEMPTS, Progress};
use super::super::tests::{TABLES, World, s0, s1, settings};
use super::super::{MoveRequest, MoveSettings, Mover, TenantMoves};
use crate::ErrorCode;
use crate::error::AppError;
use crate::fakes::tenant_mover::FakeTenantMover;
use crate::fakes::tenant_replicator::ReplicatorOp;
use crate::ports::clock::Clock as _;
use crate::ports::shard_move_control::DrainStatus;
use crate::ports::tenant_mover::{CopiedRows, PurgeProgress, TableChecksum, TenantMover};
use crate::ports::tenant_moves::{MoveMode, MoveStep, TenantMove};
use crate::ports::tenant_replicator::{
    Prerequisite, ReplicatedMove, ReplicationProgress, SourceWal, SyncState, TenantReplicator,
};

pub(super) const GIB: u64 = 1024 * 1024 * 1024;

pub(super) fn online_settings() -> MoveSettings {
    let mut s = settings();
    s.online.sample_interval = Duration::from_millis(1);
    s.online.fence_poll = Duration::from_millis(1);
    s.online.recheck = Duration::from_secs(5);
    s
}

pub(super) fn request(mode: MoveModeRequest) -> MoveRequest {
    MoveRequest {
        mode,
        verify: None,
        force: false,
    }
}

/// The steps an online move passes before cut-over, in order.
const BEFORE_CUT_OVER: [MoveStep; 9] = [
    MoveStep::Planned,
    MoveStep::Preparing,
    MoveStep::Syncing,
    MoveStep::CatchingUp,
    MoveStep::Quiescing,
    MoveStep::Fencing,
    MoveStep::Draining,
    MoveStep::FinalSync,
    MoveStep::Verifying,
];

pub(super) struct Online {
    pub(super) world: World,
    /// The rows: the world's mover, or one with more tables.
    pub(super) mover: Arc<FakeTenantMover>,
    pub(super) moves: TenantMoves,
}

impl Online {
    /// The phase-8 world with a healthy replication: lag 0, a 1 GiB slot limit.
    pub(super) fn new() -> Self {
        Self::with(online_settings())
    }

    pub(super) fn with(settings: MoveSettings) -> Self {
        let world = World::new();
        world.replicator.report(healthy());
        let moves = world.moves_with(world.mover.clone(), settings);
        Self {
            mover: world.mover.clone(),
            world,
            moves,
        }
    }

    /// Whose rows travel through `mover` (which the publication covers only for [`TABLES`]).
    pub(super) fn with_mover(mover: Arc<FakeTenantMover>) -> Self {
        let mut online = Self::new();
        let copier: Arc<dyn TenantMover> = mover.clone();
        online.moves = online.world.moves_with(copier, online_settings());
        online.mover = mover;
        online
    }

    pub(super) async fn start(&self) -> TenantMove {
        let started = self
            .moves
            .start_with(
                &self.world.org,
                &s1(),
                &request(MoveModeRequest::Online),
                "op",
            )
            .await
            .unwrap();
        assert_eq!(started.mode, MoveMode::Online);
        started
    }

    pub(super) fn node(&self, name: &str) -> Mover {
        self.moves.mover(name)
    }

    /// The subscription copied every table: every table `ready`, the rows on `s1`.
    pub(super) fn replicate(&self, m: &TenantMove) {
        let rm = ReplicatedMove::of(m);
        self.world.replicator.sync_tables(&rm, SyncState::Ready);
        for table in TABLES {
            let rows = self.mover.rows(&s0(), m.tenant, table);
            let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
            self.mover.seed(&s1(), m.tenant, table, &rows);
        }
    }

    /// Lets a deferred move be claimed again.
    pub(super) fn pass_recheck(&self) {
        self.world
            .clock
            .advance(self.moves.settings().online.recheck + Duration::from_secs(1));
    }

    /// Runs `node`'s steps of the claimed `m` until it is at `target`, replicating whenever
    /// the move defers and claiming it again.
    pub(super) async fn step_to(
        &self,
        node: &Mover,
        mut m: TenantMove,
        target: MoveStep,
    ) -> TenantMove {
        while m.step != target {
            match node.step(&m).await.unwrap() {
                Progress::Continue(next) => m = next,
                Progress::Wait(_) => m = self.world.current(m.id).await,
                Progress::Rest(rested) => {
                    assert!(!rested.step.is_finished(), "finished at {}", rested.step);
                    self.replicate(&rested);
                    self.pass_recheck();
                    m = node.claim(Some(rested.id)).await.unwrap().unwrap();
                }
                Progress::LeaseLost => panic!("lease lost at {}", m.step),
            }
        }
        m
    }

    /// Moves the clock on by `by` (past the lease) and claims `m` again with `node`.
    pub(super) async fn later(&self, node: &Mover, m: &TenantMove, by: Duration) -> TenantMove {
        self.world.clock.advance(by);
        node.claim(Some(m.id)).await.unwrap().unwrap()
    }

    /// Claims `m` with `node` and steps it to `target`.
    pub(super) async fn claimed_at(
        &self,
        node: &Mover,
        m: &TenantMove,
        target: MoveStep,
    ) -> TenantMove {
        let claimed = node.claim(Some(m.id)).await.unwrap().unwrap();
        self.step_to(node, claimed, target).await
    }

    /// Drives `m` with `node` until it rests at a finished step or `cleanup_pending`,
    /// replicating whenever it defers.
    pub(super) async fn finish(&self, node: &Mover, m: &TenantMove) -> TenantMove {
        for _ in 0..20 {
            if let Some(rested) = node.drive(Some(m.id)).await.unwrap() {
                if rested.step.is_finished() || rested.step == MoveStep::CleanupPending {
                    return rested;
                }
                self.replicate(&rested);
            }
            self.pass_recheck();
        }
        panic!("the move never rested");
    }

    pub(super) fn residency(&self) -> Option<(Residency, PlacementEpoch)> {
        self.world.shards.residency_of(&s0(), self.world.tenant)
    }

    pub(super) fn claims_paused(&self) -> bool {
        let key = (s0(), self.world.tenant);
        self.world.shards.lock().claims_paused.contains(&key)
    }

    pub(super) fn set_drain(&self, status: DrainStatus) {
        let key = (s0(), self.world.tenant);
        self.world.shards.lock().drain.insert(key, status);
    }

    /// Neither shard holds a replication object or record of `m`.
    pub(super) fn assert_no_replication(&self, m: &TenantMove) {
        for shard in [s0(), s1()] {
            assert_eq!(
                self.world.replicator.objects(&shard),
                Vec::<String>::new(),
                "{shard}"
            );
            assert!(!self.world.replicator.recorded(&shard, m.id), "{shard}");
        }
        assert!(!self.claims_paused(), "claims resumed");
    }

    pub(super) async fn subscription_enabled(&self, m: &TenantMove) -> bool {
        self.world
            .replicator
            .progress(&ReplicatedMove::of(m))
            .await
            .unwrap()
            .enabled
    }
}

/// One fence attempt of `m` (at `fencing`) by `node`: its start recorded, then the fence.
async fn fence_attempt(node: &Mover, m: &TenantMove) -> Progress {
    let Progress::Continue(started) = node.step(m).await.unwrap() else {
        panic!("the attempt's start is recorded");
    };
    assert_eq!(started.step, MoveStep::Fencing);
    node.step(&started).await.unwrap()
}

pub(super) fn healthy() -> ReplicationProgress {
    ReplicationProgress {
        max_retained_wal_bytes: Some(GIB),
        ..ReplicationProgress::default()
    }
}

// ---------------------------------------------------------------------------------------------
// The whole move
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn an_online_move_runs_every_step_and_leaves_no_replication_object() {
    let online = Online::new();
    let started = online.start().await;
    assert_eq!(started.verify_mode, VerifyMode::Full, "a small tenant");

    let a = online.node("a");
    let syncing = a.drive(Some(started.id)).await.unwrap().unwrap();
    assert_eq!(
        syncing.step,
        MoveStep::Syncing,
        "deferred until every table is ready"
    );
    assert!(syncing.lease_owner.is_none(), "released while it waits");
    assert_eq!(syncing.fenced_at, None);
    assert_eq!(
        online.residency(),
        Some((Residency::Active, PlacementEpoch::FIRST)),
        "the tenant writes on its source while it syncs"
    );
    assert!(
        a.drive(Some(started.id)).await.unwrap().is_none(),
        "not claimable before the recheck"
    );

    let rested = online.finish(&a, &started).await;
    assert_eq!(rested.step, MoveStep::CleanupPending);
    assert_eq!(rested.fence_attempts, 1);
    assert!(rested.fenced_at.is_some());
    assert_eq!(rested.verification.as_ref().unwrap()["mode"], "full");
    online.world.assert_moved().await;
    assert_eq!(online.world.mover.advanced(), [(s0(), s1())]);
    online.assert_no_replication(&rested);
    let calls = online.world.replicator.calls();
    let position = |op| calls.iter().position(|c| *c == op).unwrap();
    assert!(position(ReplicatorOp::StartTracking) < position(ReplicatorOp::EmitMarker));
    assert!(position(ReplicatorOp::EmitMarker) < position(ReplicatorOp::Disable));
    assert!(position(ReplicatorOp::Disable) < position(ReplicatorOp::Teardown));
    assert_eq!(
        calls
            .iter()
            .filter(|c| **c == ReplicatorOp::EmitMarker)
            .count(),
        1,
        "one marker per fence"
    );

    online.world.clock.advance(settings().source_retention);
    let done = online.node("b").drive(None).await.unwrap().unwrap();
    assert_eq!(done.step, MoveStep::Done);
}

#[tokio::test]
async fn cut_over_drops_the_destination_side_first_and_post_verifying_the_source_side() {
    let online = Online::new();
    let started = online.start().await;
    let a = online.node("a");
    let at = online.claimed_at(&a, &started, MoveStep::CuttingOver).await;
    assert_eq!(
        online.residency(),
        Some((Residency::Fenced, PlacementEpoch::FIRST))
    );
    assert!(
        !online.subscription_enabled(&at).await,
        "disabled at the marker"
    );
    let Progress::Continue(post) = a.step(&at).await.unwrap() else {
        panic!("cut-over recorded");
    };
    assert_eq!(post.step, MoveStep::PostVerifying);
    assert_eq!(online.world.replicator.objects(&s1()), Vec::<String>::new());
    assert!(
        !online.world.replicator.objects(&s0()).is_empty(),
        "publication and slot"
    );
    assert_eq!(online.world.placement().await.shard, s1());
    assert!(!online.claims_paused());
    let Progress::Continue(rest) = a.step(&post).await.unwrap() else {
        panic!("post-verifying recorded");
    };
    assert_eq!(rest.step, MoveStep::CleanupPending);
    online.assert_no_replication(&rest);
}

#[tokio::test]
async fn a_large_tenant_verifies_incrementally_and_full_is_refused_over_the_fence_budget() {
    let online = Online::new();
    online.world.shards.lock().rows = 1_000_000;
    let started = online.start().await;
    assert_eq!(started.verify_mode, VerifyMode::Incremental);
    let rested = online.finish(&online.node("a"), &started).await;
    assert_eq!(rested.step, MoveStep::CleanupPending);
    let report = rested.verification.unwrap();
    assert_eq!(report["mode"], "incremental");
    assert_eq!(report["tables"].as_array().unwrap().len(), TABLES.len());
    assert_eq!(report["audit_head"]["matches"], true);

    // The full checksum runs under the fence: refused when it cannot fit max_fence_seconds.
    let full = Online::new();
    full.world.shards.lock().rows = 1_000_000;
    let asked = MoveRequest {
        verify: Some(VerifyMode::Full),
        ..request(MoveModeRequest::Online)
    };
    let org = &full.world.org;
    let err = full
        .moves
        .start_with(org, &s1(), &asked, "op")
        .await
        .unwrap_err();
    assert!(err.is(ErrorCode::Conflict), "{err}");
    assert!(err.detail().contains("max_fence_seconds"), "{err}");
    assert!(full.moves.status(org).await.unwrap().is_none());

    // A tenant whose full check fits (here 20 000 rows, 3 s) may ask for it.
    full.world.shards.lock().rows = 20_000;
    let started = full
        .moves
        .start_with(org, &s1(), &asked, "op")
        .await
        .unwrap();
    assert_eq!(started.verify_mode, VerifyMode::Full);
}

/// A checksum that takes longer than any fence budget (a full check of a table that grew).
#[derive(Debug)]
struct SlowChecksums(Arc<FakeTenantMover>);

#[async_trait::async_trait]
impl TenantMover for SlowChecksums {
    fn tables(&self) -> Vec<String> {
        self.0.tables()
    }

    async fn copy_table(
        &self,
        from: &ShardId,
        to: &ShardId,
        tenant: TenantId,
        table: &str,
    ) -> Result<CopiedRows, AppError> {
        self.0.copy_table(from, to, tenant, table).await
    }

    async fn checksum(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        table: &str,
    ) -> Result<TableChecksum, AppError> {
        tokio::time::sleep(Duration::from_hours(1)).await;
        self.0.checksum(shard, tenant, table).await
    }

    async fn advance_sequences(&self, from: &ShardId, to: &ShardId) -> Result<(), AppError> {
        self.0.advance_sequences(from, to).await
    }

    async fn departed(&self, shard: &ShardId) -> Result<Vec<TenantId>, AppError> {
        self.0.departed(shard).await
    }

    async fn may_receive(&self, shard: &ShardId, tenant: TenantId) -> Result<bool, AppError> {
        self.0.may_receive(shard, tenant).await
    }

    async fn purge_departed(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        batch_rows: u32,
    ) -> Result<PurgeProgress, AppError> {
        self.0.purge_departed(shard, tenant, batch_rows).await
    }
}

#[tokio::test(start_paused = true)]
async fn a_call_under_the_fence_never_outlasts_the_budget() {
    let online = Online::new();
    let slow: Arc<dyn TenantMover> = Arc::new(SlowChecksums(online.mover.clone()));
    let moves = online.world.moves_with(slow, online_settings());
    let started = online.start().await;
    let verifying = online
        .claimed_at(&online.node("a"), &started, MoveStep::Verifying)
        .await;
    assert_eq!(verifying.verify_mode, VerifyMode::Full, "a small tenant");

    // The same lease owner, checksumming slowly.
    let a = moves.mover("a");
    let before = tokio::time::Instant::now();
    let Progress::Continue(back) = a.step(&verifying).await.unwrap() else {
        panic!("recorded");
    };
    let fenced_for = before.elapsed();
    assert!(
        fenced_for <= settings().online.max_fence,
        "the checksum was cut at the budget, not after {fenced_for:?}"
    );
    assert_eq!(back.step, MoveStep::CatchingUp, "unfenced");
    assert_eq!(back.fence_attempts, 1);
    assert_eq!(
        online.residency(),
        Some((Residency::Active, PlacementEpoch::FIRST)),
        "writes accepted again"
    );
    assert!(online.subscription_enabled(&back).await);
}

#[tokio::test]
async fn the_unpublished_outbox_is_copied_under_the_fence_and_verified() {
    let tables = [&TABLES[..], &["relationship_outbox"]].concat();
    let mover = Arc::new(FakeTenantMover::new(&tables));
    let online = Online::with_mover(mover.clone());
    let tenant = online.world.tenant;
    for table in &tables {
        mover.seed(&s0(), tenant, table, &[&format!("{table}-1")]);
    }
    let started = online.start().await;
    let rested = online.finish(&online.node("a"), &started).await;
    assert_eq!(rested.step, MoveStep::CleanupPending, "{:?}", rested.error);
    assert_eq!(
        mover.rows(&s1(), tenant, "relationship_outbox"),
        ["relationship_outbox-1"]
    );
    let report = rested.verification.unwrap();
    let outbox = &report["tables"][TABLES.len()];
    assert_eq!(
        (&outbox["table"], &outbox["matches"]),
        (&"relationship_outbox".into(), &true.into())
    );
}

#[tokio::test]
async fn a_row_that_differs_under_the_fence_aborts_naming_the_table() {
    let online = Online::new();
    let started = online.start().await;
    let a = online.node("a");
    let at = online.claimed_at(&a, &started, MoveStep::Verifying).await;
    online
        .world
        .mover
        .seed(&s1(), at.tenant, "nodes", &["nodes-1", "tampered"]);
    let aborted = a.drive(Some(at.id)).await.unwrap().unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted);
    assert_eq!(aborted.error.as_deref(), Some("verification failed: nodes"));
    assert_eq!(
        aborted.verification.as_ref().unwrap()["tables"][1]["matches"],
        false
    );
    online.world.assert_back_on_source().await;
    online.assert_no_replication(&aborted);
}

// ---------------------------------------------------------------------------------------------
// Resumption and abort
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_mover_killed_after_each_online_step_is_resumed_by_another_node() {
    for killed_after in &BEFORE_CUT_OVER[1..] {
        let online = Online::new();
        let started = online.start().await;
        let a = online.node("a");
        online.claimed_at(&a, &started, *killed_after).await;
        // `a` dies holding the lease; `b` waits for it to expire.
        assert!(online.node("b").drive(None).await.unwrap().is_none());
        online.world.expire_leases();
        let rested = online.finish(&online.node("b"), &started).await;
        assert_eq!(rested.step, MoveStep::CleanupPending, "{killed_after}");
        online.world.assert_moved().await;
        online.assert_no_replication(&rested);
    }
}

#[tokio::test]
async fn a_mover_killed_inside_each_online_step_is_resumed_and_the_step_repeats() {
    let steps = [
        &BEFORE_CUT_OVER[1..],
        &[MoveStep::CuttingOver, MoveStep::PostVerifying],
    ]
    .concat();
    for killed_in in steps {
        let online = Online::new();
        let started = online.start().await;
        let a = online.node("a");
        let at = online.claimed_at(&a, &started, killed_in).await;
        online.replicate(&at);
        // The step's writes happen, then the node dies before recording it.
        online.world.store.fail_next_advance();
        assert!(a.step(&at).await.is_err(), "{killed_in}");
        online.world.expire_leases();
        let rested = online.finish(&online.node("b"), &started).await;
        assert_eq!(rested.step, MoveStep::CleanupPending, "{killed_in}");
        online.world.assert_moved().await;
        online.assert_no_replication(&rested);
    }
}

#[tokio::test]
async fn an_abort_in_each_online_step_before_cut_over_tears_down_and_restores_the_source() {
    for step in BEFORE_CUT_OVER {
        let online = Online::new();
        let started = online.start().await;
        let a = online.node("a");
        online.claimed_at(&a, &started, step).await;
        let requested = online.moves.abort(&online.world.org, "operator").await;
        assert!(requested.unwrap().abort_requested, "{step}");
        let aborted = a.drive(Some(started.id)).await.unwrap().unwrap();
        assert_eq!(aborted.step, MoveStep::Aborted, "{step}");
        assert_eq!(aborted.error.as_deref(), Some("aborted by operator"));
        online.world.assert_back_on_source().await;
        online.assert_no_replication(&aborted);
        // A new move of the tenant may start.
        online.start().await;
    }
}

#[tokio::test]
async fn an_abort_with_the_destination_down_gives_the_writes_back_and_retries_the_teardown() {
    let online = Online::new();
    let started = online.start().await;
    let a = online.node("a");
    online.claimed_at(&a, &started, MoveStep::Draining).await;
    online.world.replicator.set_down(&s1(), true);
    online
        .moves
        .abort(&online.world.org, "operator")
        .await
        .unwrap();
    assert!(a.drive(Some(started.id)).await.is_err());
    assert_eq!(
        online.residency(),
        Some((Residency::Active, PlacementEpoch::FIRST)),
        "unfenced before the teardown"
    );
    assert!(!online.claims_paused());
    assert_eq!(
        online.world.replicator.objects(&s0()),
        Vec::<String>::new(),
        "the reachable source retains no WAL while the destination is down"
    );
    assert!(!online.world.replicator.recorded(&s0(), started.id));
    assert!(
        online.world.replicator.recorded(&s1(), started.id),
        "the destination's side waits for it"
    );
    online.world.replicator.set_down(&s1(), false);
    online.world.clock.advance(settings().retry_after);
    let aborted = online.node("b").drive(None).await.unwrap().unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted);
    online.world.assert_back_on_source().await;
    online.assert_no_replication(&aborted);
}

#[tokio::test]
async fn a_destination_holding_the_tenant_aborts_before_any_subscription() {
    let online = Online::new();
    online
        .world
        .replicator
        .hold_rows(&s1(), online.world.tenant);
    let started = online.start().await;
    let aborted = online
        .node("a")
        .drive(Some(started.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted);
    assert!(
        aborted
            .error
            .as_deref()
            .unwrap()
            .contains("already holds rows")
    );
    online.assert_no_replication(&aborted);
    online.world.assert_back_on_source().await;
}

#[tokio::test]
async fn a_replication_failure_aborts() {
    let failures: [(&str, ReplicationProgress); 4] = [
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
        (
            "unbounded",
            ReplicationProgress {
                max_retained_wal_bytes: None,
                ..healthy()
            },
        ),
    ];
    for (expected, progress) in failures {
        let online = Online::new();
        let started = online.start().await;
        online.world.replicator.report(progress);
        let aborted = online
            .node("a")
            .drive(Some(started.id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(aborted.step, MoveStep::Aborted, "{expected}");
        assert!(
            aborted
                .error
                .as_deref()
                .unwrap_or_default()
                .contains(expected),
            "{expected}: {:?}",
            aborted.error
        );
        online.world.assert_back_on_source().await;
        online.assert_no_replication(&aborted);
    }
}

#[tokio::test]
async fn a_sync_longer_than_max_sync_hours_aborts() {
    let online = Online::new();
    let started = online.start().await;
    let a = online.node("a");
    let syncing = a.drive(Some(started.id)).await.unwrap().unwrap();
    assert_eq!(syncing.step, MoveStep::Syncing);
    online.world.clock.advance(Duration::from_hours(25));
    let aborted = a.drive(Some(started.id)).await.unwrap().unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted);
    assert!(aborted.error.unwrap().contains("max_sync_hours"));
}

#[tokio::test]
async fn a_destination_down_during_the_sync_waits_then_aborts_and_is_torn_down_once_back() {
    let online = Online::new();
    let started = online.start().await;
    let a = online.node("a");
    let syncing = a.drive(Some(started.id)).await.unwrap().unwrap();
    assert_eq!(syncing.step, MoveStep::Syncing);

    // Unreachable for a while: the move waits, the tenant writes on its source.
    online.world.replicator.set_down(&s1(), true);
    online.pass_recheck();
    let waiting = a.drive(Some(started.id)).await.unwrap().unwrap();
    assert_eq!(waiting.step, MoveStep::Syncing, "deferred, not aborted");
    assert!(!waiting.abort_requested);
    assert!(waiting.lease_owner.is_none());
    assert_eq!(
        online.residency(),
        Some((Residency::Active, PlacementEpoch::FIRST))
    );

    // Longer than the move allows: abort. The source's side goes at once, the destination's
    // waits for it to come back.
    online.world.clock.advance(Duration::from_hours(25));
    assert!(a.drive(Some(started.id)).await.is_err(), "s1 still down");
    let aborting = online.world.current(started.id).await;
    assert!(aborting.abort_requested);
    assert!(aborting.error.unwrap().contains("max_sync_hours"));
    assert_eq!(
        online.residency(),
        Some((Residency::Active, PlacementEpoch::FIRST))
    );
    assert_eq!(online.world.replicator.objects(&s0()), Vec::<String>::new());

    online.world.replicator.set_down(&s1(), false);
    online.world.clock.advance(settings().retry_after);
    let aborted = online.node("b").drive(None).await.unwrap().unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted);
    online.world.assert_back_on_source().await;
    online.assert_no_replication(&aborted);
}

#[tokio::test]
async fn a_catching_up_move_waits_for_an_unreachable_shard() {
    let online = Online::new();
    let started = online.start().await;
    let a = online.node("a");
    let catching_up = online.claimed_at(&a, &started, MoveStep::CatchingUp).await;
    online.world.replicator.set_down(&s1(), true);
    let Progress::Rest(rested) = a.step(&catching_up).await.unwrap() else {
        panic!("deferred while s1 cannot be reached");
    };
    assert_eq!(rested.step, MoveStep::CatchingUp);
    assert!(!rested.abort_requested);
    online.world.replicator.set_down(&s1(), false);
    let rested = online.finish(&a, &started).await;
    assert_eq!(rested.step, MoveStep::CleanupPending);
}

// ---------------------------------------------------------------------------------------------
// The fence gate (task 3.2)
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_lag_over_either_threshold_never_fences() {
    let lagging = [
        ReplicationProgress {
            lag_bytes: 16 * 1024 * 1024 + 1,
            ..healthy()
        },
        ReplicationProgress {
            lag: Some(Duration::from_millis(501)),
            ..healthy()
        },
    ];
    for lag in lagging {
        let online = Online::new();
        let started = online.start().await;
        let a = online.node("a");
        let catching_up = online.claimed_at(&a, &started, MoveStep::CatchingUp).await;
        online.world.replicator.report(lag.clone());
        for _ in 0..3 {
            let Progress::Rest(rested) = a.step(&catching_up).await.unwrap() else {
                panic!("deferred while the lag is over the threshold");
            };
            assert_eq!(rested.step, MoveStep::CatchingUp);
            assert_eq!(
                online.residency(),
                Some((Residency::Active, PlacementEpoch::FIRST))
            );
            online.pass_recheck();
            a.claim(Some(started.id)).await.unwrap().unwrap();
        }
        online.world.replicator.report(healthy());
        let rested = online.finish(&a, &started).await;
        assert_eq!(rested.step, MoveStep::CleanupPending);
    }
}

#[tokio::test]
async fn a_long_job_delays_the_fence_without_fencing_then_goes_back_once_then_aborts() {
    let online = Online::new();
    let started = online.start().await;
    let a = online.node("a");
    let quiescing = online.claimed_at(&a, &started, MoveStep::Quiescing).await;
    online.set_drain(DrainStatus {
        running_jobs: 1,
        ..DrainStatus::default()
    });
    assert!(matches!(
        a.step(&quiescing).await.unwrap(),
        Progress::Wait(_)
    ));
    assert!(online.claims_paused(), "no new claim of the tenant's jobs");
    assert_eq!(
        online.residency(),
        Some((Residency::Active, PlacementEpoch::FIRST)),
        "writes go on"
    );

    // Past the drain timeout: claims resumed, back to catching up once.
    let quiescing = online.later(&a, &quiescing, settings().drain_timeout).await;
    let Progress::Continue(back) = a.step(&quiescing).await.unwrap() else {
        panic!("recorded");
    };
    assert_eq!(back.step, MoveStep::CatchingUp);
    assert!(!online.claims_paused());
    let again = online.step_to(&a, back, MoveStep::Quiescing).await;
    let again = online.later(&a, &again, settings().drain_timeout).await;
    let Progress::Continue(aborting) = a.step(&again).await.unwrap() else {
        panic!("abort requested");
    };
    assert!(aborting.abort_requested);
    assert!(aborting.error.unwrap().contains("still ran"));
    let aborted = a.drive(Some(started.id)).await.unwrap().unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted);
    online.assert_no_replication(&aborted);
}

#[tokio::test]
async fn a_job_that_finishes_lets_the_fence_start() {
    let online = Online::new();
    let started = online.start().await;
    let a = online.node("a");
    let quiescing = online.claimed_at(&a, &started, MoveStep::Quiescing).await;
    online.set_drain(DrainStatus {
        running_jobs: 1,
        ..DrainStatus::default()
    });
    assert!(matches!(
        a.step(&quiescing).await.unwrap(),
        Progress::Wait(_)
    ));
    online.set_drain(DrainStatus::default());
    let Progress::Continue(fencing) = a.step(&quiescing).await.unwrap() else {
        panic!("recorded");
    };
    assert_eq!(fencing.step, MoveStep::Fencing);
    assert!(online.claims_paused(), "until cut-over");
}

#[tokio::test]
async fn a_fence_lock_never_granted_retries_without_fencing_then_aborts() {
    let recorder = Box::leak(Box::new(
        metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder(),
    ));
    let metrics = recorder.handle();
    let _guard = metrics::set_default_local_recorder(recorder);
    let online = Online::new();
    let started = online.start().await;
    let a = online.node("a");
    let fencing = online.claimed_at(&a, &started, MoveStep::Fencing).await;
    online.world.shards.lock().busy_locks.insert(s0(), 3);
    let Progress::Continue(back) = fence_attempt(&a, &fencing).await else {
        panic!("recorded");
    };
    assert_eq!(back.step, MoveStep::CatchingUp);
    assert_eq!(back.fence_attempts, 1);
    assert_eq!(back.fenced_at, None);
    assert_eq!(
        online.residency(),
        Some((Residency::Active, PlacementEpoch::FIRST)),
        "never fenced"
    );
    assert!(!online.claims_paused());

    // Granted on a later attempt: the move goes on.
    let fencing = online.step_to(&a, back, MoveStep::Fencing).await;
    online.world.shards.lock().busy_locks.insert(s0(), 2);
    let Progress::Continue(draining) = fence_attempt(&a, &fencing).await else {
        panic!("recorded");
    };
    assert_eq!(draining.step, MoveStep::Draining);
    assert_eq!(draining.fence_attempts, 2);

    // Never granted, on the last allowed attempt: abort.
    let online = Online::new();
    let started = online.start().await;
    let a = online.node("a");
    let mut m = online.claimed_at(&a, &started, MoveStep::Fencing).await;
    online.world.shards.lock().busy_locks.insert(s0(), 100);
    for attempt in 1..=2 {
        let Progress::Continue(back) = fence_attempt(&a, &m).await else {
            panic!("recorded");
        };
        assert_eq!(
            (back.step, back.fence_attempts),
            (MoveStep::CatchingUp, attempt)
        );
        m = online.step_to(&a, back, MoveStep::Fencing).await;
    }
    let Progress::Continue(aborting) = fence_attempt(&a, &m).await else {
        panic!("abort requested");
    };
    assert!(aborting.error.unwrap().contains("in 3 attempts"));
    let aborted = a.drive(Some(started.id)).await.unwrap().unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted);
    online.world.assert_back_on_source().await;

    // Only the attempt that aborted the move ended a fence attempt in the metric.
    let attempts: Vec<String> = metrics
        .render()
        .lines()
        .filter(|l| l.starts_with(FENCE_ATTEMPTS))
        .map(str::to_owned)
        .collect();
    assert_eq!(
        attempts,
        [format!("{FENCE_ATTEMPTS}{{result=\"aborted\"}} 1")]
    );
}

// ---------------------------------------------------------------------------------------------
// The fence budget (task 3.3)
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_fence_over_the_budget_unfences_and_retries_then_the_last_attempt_aborts() {
    let online = Online::new();
    let started = online.start().await;
    let a = online.node("a");
    let budget = online.moves.settings().online.max_fence;
    let mut m = online.claimed_at(&a, &started, MoveStep::Draining).await;
    for attempt in 1..=3 {
        assert_eq!(m.fence_attempts, attempt);
        assert_eq!(
            online.residency(),
            Some((Residency::Fenced, PlacementEpoch::FIRST))
        );
        // The audit writer never catches up: the drain outlasts the fence budget.
        online.set_drain(DrainStatus {
            unchained_events: 1,
            ..DrainStatus::default()
        });
        assert!(matches!(a.step(&m).await.unwrap(), Progress::Wait(_)));
        online.world.clock.advance(budget + Duration::from_secs(1));
        let Progress::Continue(next) = a.step(&m).await.unwrap() else {
            panic!("recorded");
        };
        if attempt == 3 {
            assert!(next.abort_requested);
            assert!(next.error.unwrap().contains("max_fence_seconds"));
            break;
        }
        assert_eq!(next.step, MoveStep::CatchingUp);
        assert_eq!(next.fenced_at, None);
        assert_eq!(
            online.residency(),
            Some((Residency::Active, PlacementEpoch::FIRST)),
            "writes accepted on the source again"
        );
        assert_eq!(online.world.placement().await.state, PlacementState::Active);
        assert!(!online.claims_paused());
        assert!(online.subscription_enabled(&next).await);
        online.set_drain(DrainStatus::default());
        m = online.step_to(&a, next, MoveStep::Draining).await;
    }
    let aborted = a.drive(Some(started.id)).await.unwrap().unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted);
    online.world.assert_back_on_source().await;
    online.assert_no_replication(&aborted);
}

/// Node `a` fences the tenant in `fencing`, then dies before recording `draining`; its lease
/// expires after the fence budget. The move as node `b` claims it, and when `a` started fencing.
async fn killed_fenced_in_fencing(online: &Online) -> (TenantMove, Timestamp) {
    let started = online.start().await;
    let a = online.node("a");
    let fencing = online.claimed_at(&a, &started, MoveStep::Fencing).await;
    let fence_start = online.world.clock.now();
    let Progress::Continue(fencing) = a.step(&fencing).await.unwrap() else {
        panic!("the attempt's start is recorded");
    };
    assert!(fencing.replication.as_ref().unwrap()["fence_started_ms"].is_i64());
    online.world.store.fail_next_step_change();
    assert!(a.step(&fencing).await.is_err());
    assert_eq!(
        online.residency(),
        Some((Residency::Fenced, PlacementEpoch::FIRST))
    );
    online.world.expire_leases();
    let budget = online.moves.settings().online.max_fence;
    assert!(online.world.clock.now() > fence_start + budget);
    let claimed = online.node("b").claim(Some(started.id)).await.unwrap();
    let claimed = claimed.unwrap();
    assert_eq!(claimed.step, MoveStep::Fencing);
    (claimed, fence_start)
}

#[tokio::test]
async fn a_node_resuming_a_fence_counts_the_time_its_predecessor_held_it() {
    let online = Online::new();
    let (claimed, fence_start) = killed_fenced_in_fencing(&online).await;
    let b = online.node("b");
    let Progress::Continue(draining) = b.step(&claimed).await.unwrap() else {
        panic!("recorded");
    };
    assert_eq!(draining.fence_attempts, 1);
    assert_eq!(draining.step, MoveStep::Draining);
    let fenced_at = draining.fenced_at.unwrap();
    assert!(
        fenced_at <= fence_start,
        "{fenced_at} counts from {fence_start}"
    );
    assert!(draining.replication.as_ref().unwrap()["fence_started_ms"].is_null());
    // The budget is spent: `b` unfences at once.
    let Progress::Continue(back) = b.step(&draining).await.unwrap() else {
        panic!("unfenced");
    };
    assert_eq!((back.step, back.fenced_at), (MoveStep::CatchingUp, None));
    assert_eq!(
        online.residency(),
        Some((Residency::Active, PlacementEpoch::FIRST))
    );
    let rested = online.finish(&b, &claimed).await;
    assert_eq!(rested.step, MoveStep::CleanupPending);
    assert_eq!(rested.fence_attempts, 2);
}

#[tokio::test]
async fn a_resumed_fence_whose_lock_is_not_granted_gives_the_writes_back() {
    let online = Online::new();
    let (claimed, _) = killed_fenced_in_fencing(&online).await;
    online.world.shards.lock().busy_locks.insert(s0(), 100);
    let Progress::Continue(back) = online.node("b").step(&claimed).await.unwrap() else {
        panic!("recorded");
    };
    assert_eq!((back.step, back.fenced_at), (MoveStep::CatchingUp, None));
    assert!(back.replication.as_ref().unwrap()["fence_started_ms"].is_null());
    assert_eq!(
        online.residency(),
        Some((Residency::Active, PlacementEpoch::FIRST)),
        "the fence its predecessor took is lifted"
    );
    assert_eq!(online.world.placement().await.state, PlacementState::Active);
    assert!(!online.claims_paused());
}

#[tokio::test]
async fn a_marker_not_applied_within_the_budget_unfences_and_re_enables_the_subscription() {
    let online = Online::new();
    let started = online.start().await;
    let a = online.node("a");
    let final_sync = online.claimed_at(&a, &started, MoveStep::FinalSync).await;
    online.world.replicator.stall(true);
    let Progress::Continue(marked) = a.step(&final_sync).await.unwrap() else {
        panic!("the marker is recorded");
    };
    assert_eq!(marked.step, MoveStep::FinalSync);
    assert!(marked.replication.as_ref().unwrap()["marker"].is_string());
    assert!(matches!(a.step(&marked).await.unwrap(), Progress::Wait(_)));
    online
        .world
        .clock
        .advance(online.moves.settings().online.max_fence + Duration::from_secs(1));
    let Progress::Continue(back) = a.step(&marked).await.unwrap() else {
        panic!("unfenced");
    };
    assert_eq!(back.step, MoveStep::CatchingUp);
    assert!(back.replication.as_ref().unwrap()["marker"].is_null());
    assert!(online.subscription_enabled(&back).await);
    assert_eq!(
        online.residency(),
        Some((Residency::Active, PlacementEpoch::FIRST))
    );

    // The next fence emits its own marker and cuts over.
    online.world.replicator.stall(false);
    let rested = online.finish(&a, &started).await;
    assert_eq!(rested.step, MoveStep::CleanupPending);
    assert_eq!(rested.fence_attempts, 2);
    let markers = online
        .world
        .replicator
        .calls()
        .into_iter()
        .filter(|c| *c == ReplicatorOp::EmitMarker)
        .count();
    assert_eq!(markers, 2);
}

// ---------------------------------------------------------------------------------------------
// Modes and concurrency (task 3.5)
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn auto_moves_online_when_the_probe_passes_and_fenced_otherwise() {
    let online = Online::new();
    let auto = request(MoveModeRequest::Auto);
    let started = online
        .moves
        .start_with(&online.world.org, &s1(), &auto, "op")
        .await
        .unwrap();
    assert_eq!(started.mode, MoveMode::Online);

    let fallback = Online::new();
    fallback
        .world
        .replicator
        .miss(&s0(), Prerequisite::WalLevel);
    let started = fallback
        .moves
        .start_with(&fallback.world.org, &s1(), &auto, "op")
        .await
        .unwrap();
    assert_eq!(
        (started.mode, started.verify_mode),
        (MoveMode::Fenced, VerifyMode::Full)
    );
    let rested = fallback
        .node("a")
        .drive(Some(started.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rested.step, MoveStep::CleanupPending, "a fenced move");
    assert_eq!(
        fallback.world.replicator.objects(&s0()),
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn online_refuses_naming_the_prerequisites_and_auto_refuses_an_over_budget_fallback() {
    let online = Online::new();
    online.world.replicator.miss(&s0(), Prerequisite::WalLevel);
    online
        .world
        .replicator
        .miss(&s1(), Prerequisite::ApplyWorkers);
    let org = &online.world.org;
    let err = online
        .moves
        .start_with(org, &s1(), &request(MoveModeRequest::Online), "op")
        .await
        .unwrap_err();
    assert!(err.is(ErrorCode::Conflict));
    assert!(err.detail().contains("s0: wal_level (missing)"), "{err}");
    assert!(err.detail().contains("s1: max_logical_replication_workers"));

    online.world.shards.lock().rows = 100_000_000;
    let err = online
        .moves
        .start_with(org, &s1(), &request(MoveModeRequest::Auto), "op")
        .await
        .unwrap_err();
    assert!(err.is(ErrorCode::Conflict));
    assert!(err.detail().contains("wal_level"), "{err}");
    assert!(err.detail().contains("move.max_fenced_seconds"), "{err}");
    assert!(
        online.moves.status(org).await.unwrap().is_none(),
        "nothing recorded"
    );

    let incremental = MoveRequest {
        verify: Some(VerifyMode::Incremental),
        ..request(MoveModeRequest::Fenced)
    };
    let err = online
        .moves
        .start_with(org, &s1(), &incremental, "op")
        .await
        .unwrap_err();
    assert!(err.is(ErrorCode::InvalidRequest), "{err}");

    // `auto` falling back to fenced does not drop `--verify incremental` silently.
    online.world.shards.lock().rows = 8;
    let incremental = MoveRequest {
        verify: Some(VerifyMode::Incremental),
        ..request(MoveModeRequest::Auto)
    };
    let err = online
        .moves
        .start_with(org, &s1(), &incremental, "op")
        .await
        .unwrap_err();
    assert!(err.is(ErrorCode::Conflict), "{err}");
    assert!(err.detail().contains("--verify incremental"), "{err}");
    assert!(err.detail().contains("wal_level"), "{err}");

    // An unreachable shard is no fallback: nothing fails open.
    online.world.replicator.set_down(&s1(), true);
    let err = online
        .moves
        .start_with(org, &s1(), &request(MoveModeRequest::Auto), "op")
        .await
        .unwrap_err();
    assert!(err.is(ErrorCode::ShardUnavailable), "{err}");
}

#[tokio::test]
async fn a_prerequisite_lost_after_the_start_aborts_in_planned() {
    let online = Online::new();
    let started = online.start().await;
    online
        .world
        .replicator
        .miss(&s0(), Prerequisite::WalRetention);
    let aborted = online
        .node("a")
        .drive(Some(started.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted);
    assert!(aborted.error.unwrap().contains("max_slot_wal_keep_size"));
}

/// L10: a source whose WAL rate times the estimated sync exceeds
/// `max_retained_wal_fraction` of its slot limit is refused at the start and aborts in
/// `planned`, unless `--force`; an unmeasured rate leaves it to the retained-WAL abort.
#[tokio::test]
async fn a_sync_that_would_retain_too_much_wal_is_refused_unless_forced() {
    let online = Online::new();
    // 2 000 000 rows: a 100 s sync at 20 000 rows/s; 6 MiB/s of WAL retains 600 MiB, over half
    // of the 1 GiB limit.
    online.world.shards.lock().rows = 2_000_000;
    let busy = SourceWal {
        bytes_per_second: 6 * 1024 * 1024,
        keep_bytes: Some(GIB),
    };
    online.world.replicator.set_source_wal(Some(busy));
    let org = &online.world.org;
    let asked = request(MoveModeRequest::Online);
    let err = online
        .moves
        .start_with(org, &s1(), &asked, "op")
        .await
        .unwrap_err();
    assert!(err.is(ErrorCode::Conflict), "{err}");
    let detail = err.detail();
    assert!(
        detail.contains("max_retained_wal_fraction (0.5)"),
        "{detail}"
    );
    assert!(detail.contains("--force"), "{detail}");
    assert!(online.moves.status(org).await.unwrap().is_none());

    // 4 MiB/s retains 400 MiB: within budget.
    let calm = SourceWal {
        bytes_per_second: 4 * 1024 * 1024,
        ..busy
    };
    online.world.replicator.set_source_wal(Some(calm));
    let started = online.start().await;
    // The rate rises before the mover runs `planned`: the move aborts there.
    online.world.replicator.set_source_wal(Some(busy));
    let aborted = online
        .node("a")
        .drive(Some(started.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted);
    assert!(aborted.error.unwrap().contains("bytes of WAL per second"));

    // Forced, the same move starts and passes `planned`.
    let forced = MoveRequest {
        force: true,
        ..asked
    };
    let started = online
        .moves
        .start_with(org, &s1(), &forced, "op")
        .await
        .unwrap();
    let a = online.node("a");
    let claimed = a.claim(Some(started.id)).await.unwrap().unwrap();
    let prepared = online.step_to(&a, claimed, MoveStep::Preparing).await;
    assert_eq!(prepared.step, MoveStep::Preparing);

    // Without a measured rate the start is not refused.
    let unmeasured = Online::new();
    unmeasured.world.shards.lock().rows = 2_000_000;
    unmeasured.world.replicator.set_source_wal(None);
    unmeasured.start().await;
}

#[tokio::test]
async fn a_second_online_move_from_the_same_source_waits_for_the_first() {
    let online = Online::new();
    let (_, org_b) = online.world.add_tenant(0xb, "org-b");
    let first = online.start().await;
    let a = online.node("a");
    let syncing = a.drive(Some(first.id)).await.unwrap().unwrap();
    assert_eq!(syncing.step, MoveStep::Syncing);

    let second = online
        .moves
        .start_with(&org_b, &s1(), &request(MoveModeRequest::Online), "op")
        .await
        .unwrap();
    let waiting = a.drive(Some(second.id)).await.unwrap().unwrap();
    assert_eq!(waiting.step, MoveStep::Planned, "deferred behind the first");
    assert!(
        online.world.replicator.objects(&s1()).len() == 1,
        "one subscription"
    );

    let done = online.finish(&a, &first).await;
    assert_eq!(done.step, MoveStep::CleanupPending);
    online.pass_recheck();
    let next = a.drive(Some(second.id)).await.unwrap().unwrap();
    assert_eq!(
        next.step,
        MoveStep::Syncing,
        "started once the first was done"
    );
}

#[tokio::test]
async fn a_move_in_post_verifying_no_longer_holds_the_limit() {
    let online = Online::new();
    let (_, org_b) = online.world.add_tenant(0xb, "org-b");
    let first = online.start().await;
    let a = online.node("a");
    let verifying = online.claimed_at(&a, &first, MoveStep::PostVerifying).await;
    assert_eq!(verifying.step, MoveStep::PostVerifying);

    let second = online
        .moves
        .start_with(&org_b, &s1(), &request(MoveModeRequest::Online), "op")
        .await
        .unwrap();
    let next = a.drive(Some(second.id)).await.unwrap().unwrap();
    assert_eq!(next.step, MoveStep::Syncing, "pass 3 decodes no WAL");
}

#[tokio::test]
async fn a_higher_limit_lets_two_online_moves_run_together() {
    let mut settings = online_settings();
    settings.online.max_per_source_shard = 2;
    settings.online.max_per_destination_shard = 2;
    let online = Online::with(settings);
    let (_, org_b) = online.world.add_tenant(0xb, "org-b");
    let first = online.start().await;
    let second = online
        .moves
        .start_with(&org_b, &s1(), &request(MoveModeRequest::Online), "op")
        .await
        .unwrap();
    let a = online.node("a");
    for m in [&first, &second] {
        let rested = a.drive(Some(m.id)).await.unwrap().unwrap();
        assert_eq!(rested.step, MoveStep::Syncing);
    }
}

/// The operator API's counts are read with the record's own parser, so they follow its format.
#[tokio::test]
async fn the_replication_counts_read_what_the_steps_record() {
    let online = Online::new();
    let mut m = online.start().await;
    let mut replication = super::Replication::of(&m);
    replication.sync_restarts = 3;
    replication.pass1.chunks = 9;
    m.replication = Some(replication.to_value());
    let progress = super::ReplicationCounts::of(&m);
    assert_eq!((progress.sync_restarts, progress.pass1_chunks), (3, 9));
}
