//! The janitor over the in-memory replicator and a catalog of moves by ID.

use std::sync::Mutex;

use rustdrive_domain::TenantId;
use rustdrive_domain::shard::{PlacementEpoch, PlacementState, VerifyMode};
use serde_json::Value;
use uuid::Uuid;

use super::*;
use crate::ErrorCode;
use crate::fakes::tenant_replicator::{FakeTenantReplicator, ReplicatorOp};
use crate::fakes::{FakeClock, FakeSingletonLock};
use crate::metrics::testing::recorded;
use crate::ports::SingletonLock;
use crate::ports::tenant_moves::{NewMove, StepChange};
use crate::ports::tenant_replicator::ReplicatedMove;

const TABLES: &[&str] = &["tenants", "nodes"];

fn shard(id: &str) -> ShardId {
    ShardId::parse(id).unwrap()
}

fn replicated(n: u128) -> ReplicatedMove {
    ReplicatedMove {
        id: MoveId(Uuid::from_u128(n)),
        tenant: TenantId::from_uuid(Uuid::from_u128(0xa0 + n)),
        from: shard("s0"),
        to: shard("s1"),
    }
}

fn catalog_move(r: &ReplicatedMove, step: MoveStep) -> TenantMove {
    let at = time::macros::datetime!(2026-12-04 11:00 UTC);
    TenantMove {
        id: r.id,
        tenant: r.tenant,
        from: r.from.clone(),
        to: r.to.clone(),
        from_epoch: PlacementEpoch(1),
        mode: MoveMode::Online,
        verify_mode: VerifyMode::Incremental,
        step,
        force: false,
        estimate_seconds: None,
        fenced_at: None,
        verification: None,
        replication: None,
        fence_attempts: 0,
        error: None,
        abort_requested: false,
        lease_owner: None,
        started_by: "ops".into(),
        started_at: at,
        step_started_at: at,
        run_after: None,
        finished_at: None,
    }
}

/// The catalog as the janitor reads it: moves by ID, or unreachable.
#[derive(Debug, Default)]
struct Catalog {
    moves: Mutex<BTreeMap<MoveId, TenantMove>>,
    down: Mutex<bool>,
}

impl Catalog {
    fn put(&self, m: TenantMove) {
        self.moves.lock().unwrap().insert(m.id, m);
    }

    fn forget(&self, id: MoveId) {
        self.moves.lock().unwrap().remove(&id);
    }
}

#[async_trait]
impl MoveStore for Catalog {
    async fn create(&self, _: &NewMove) -> Result<TenantMove, AppError> {
        unimplemented!("the janitor only reads moves")
    }
    async fn get(&self, id: MoveId) -> Result<Option<TenantMove>, AppError> {
        if *self.down.lock().unwrap() {
            return Err(AppError::unavailable("catalog down"));
        }
        Ok(self.moves.lock().unwrap().get(&id).cloned())
    }
    async fn latest(&self, _: TenantId) -> Result<Option<TenantMove>, AppError> {
        unimplemented!()
    }
    async fn claim(
        &self,
        _: Option<MoveId>,
        _: &str,
        _: Duration,
    ) -> Result<Option<TenantMove>, AppError> {
        unimplemented!()
    }
    async fn renew(&self, _: MoveId, _: &str, _: Duration) -> Result<bool, AppError> {
        unimplemented!()
    }
    async fn advance(
        &self,
        _: MoveId,
        _: &str,
        _: MoveStep,
        _: &StepChange,
    ) -> Result<Option<TenantMove>, AppError> {
        unimplemented!()
    }
    async fn release(&self, _: MoveId, _: &str) -> Result<(), AppError> {
        unimplemented!()
    }
    async fn release_source(&self, _: MoveId, _: &str) -> Result<Option<TenantMove>, AppError> {
        unimplemented!("the janitor never releases a source")
    }
    async fn defer(&self, _: MoveId, _: &str, _: Timestamp) -> Result<(), AppError> {
        unimplemented!()
    }
    async fn request_abort(
        &self,
        _: MoveId,
        _: &str,
        _: Option<&Value>,
    ) -> Result<TenantMove, AppError> {
        unimplemented!()
    }
    async fn unfinished(&self) -> Result<Vec<(MoveStep, u64)>, AppError> {
        unimplemented!()
    }
    async fn running(&self) -> Result<Vec<TenantMove>, AppError> {
        unimplemented!()
    }
    async fn set_placement(
        &self,
        _: &TenantMove,
        _: &str,
        _: &ShardId,
        _: PlacementEpoch,
        _: PlacementState,
    ) -> Result<bool, AppError> {
        unimplemented!()
    }
}

struct World {
    replicator: Arc<FakeTenantReplicator>,
    catalog: Arc<Catalog>,
    clock: Arc<FakeClock>,
}

impl World {
    fn new() -> Self {
        Self {
            replicator: Arc::new(FakeTenantReplicator::new(TABLES)),
            catalog: Arc::new(Catalog::default()),
            clock: Arc::new(FakeClock::default()),
        }
    }

    fn janitor(&self, on: &str) -> ReplicationJanitor {
        ReplicationJanitor::new(
            self.replicator.clone(),
            self.catalog.clone(),
            self.clock.clone(),
            shard(on),
        )
    }

    /// A move that created its objects on both shards and left a table-sync slot.
    async fn started(&self, n: u128, step: MoveStep) -> ReplicatedMove {
        let m = replicated(n);
        self.replicator.start(&m).await.unwrap();
        self.replicator.leave_sync_slot(&m, 16_384);
        self.catalog.put(catalog_move(&m, step));
        m
    }

    fn objects(&self, on: &str) -> Vec<String> {
        self.replicator.objects(&shard(on))
    }
}

async fn tick(janitor: &ReplicationJanitor) -> Result<(), AppError> {
    let lock = FakeSingletonLock::default();
    let mut guard = lock.try_acquire(janitor.name()).await.unwrap().unwrap();
    janitor.tick(guard.as_mut()).await
}

/// A killed move leaves a publication, its main and a table-sync slot on the source, and a
/// subscription on the destination: once the catalog says it aborted (or finished), each
/// shard's janitor drops its side, record included; a running move's objects stay.
#[tokio::test]
async fn a_finished_moves_objects_are_dropped_and_a_running_ones_kept() {
    let world = World::new();
    let running = world.started(1, MoveStep::Syncing).await;
    let aborted = world.started(2, MoveStep::Aborted).await;
    let done = world.started(3, MoveStep::Done).await;
    assert_eq!(world.objects("s0").len(), 9, "3 publications, 6 slots");

    for on in ["s0", "s1"] {
        tick(&world.janitor(on)).await.unwrap();
    }
    let kept = running.name();
    let left = world.objects("s0");
    assert_eq!(
        left.len(),
        3,
        "the running move's publication and slots: {left:?}"
    );
    assert_eq!(left.iter().filter(|o| **o == kept).count(), 2, "{left:?}");
    assert_eq!(world.objects("s1"), [kept]);
    for gone in [&aborted, &done] {
        assert!(!world.replicator.recorded(&shard("s0"), gone.id));
        assert!(!world.replicator.recorded(&shard("s1"), gone.id));
    }
    assert!(world.replicator.recorded(&shard("s0"), running.id));
}

/// A move in `cleanup_pending` holds nothing in use (`post_verifying` dropped its source side;
/// what is left was missed), and neither does a fenced move, which never replicates; a move in
/// `post_verifying` still drops its own.
#[tokio::test]
async fn objects_left_at_cleanup_pending_or_by_a_fenced_move_are_dropped() {
    let world = World::new();
    world.started(1, MoveStep::CleanupPending).await;
    let fenced = world.started(3, MoveStep::Syncing).await;
    world.catalog.put(TenantMove {
        mode: MoveMode::Fenced,
        ..catalog_move(&fenced, MoveStep::Copying)
    });
    let after = world.started(2, MoveStep::PostVerifying).await;
    tick(&world.janitor("s0")).await.unwrap();
    assert_eq!(
        world.objects("s0").len(),
        3,
        "post_verifying still drops its own"
    );
    assert!(world.replicator.recorded(&shard("s0"), after.id));
}

/// A catalog restored from a backup older than the move: its objects stay for an hour from
/// when the janitor first saw them, then go.
#[tokio::test]
async fn a_move_unknown_to_the_catalog_is_dropped_after_an_hour() {
    let world = World::new();
    let lost = world.started(1, MoveStep::Syncing).await;
    world.catalog.forget(lost.id);
    let janitor = world.janitor("s0");

    let ((), seen) = recorded(async { tick(&janitor).await.unwrap() }).await;
    assert_eq!(world.objects("s0").len(), 3, "kept within the hour");
    let gauge = |r: &crate::metrics::testing::Recorded, kind| {
        r.value(ORPHANED_OBJECTS, &[("shard", "s0"), ("kind", kind)])
    };
    assert_eq!(gauge(&seen, "publication"), Some(1.0));
    assert_eq!(gauge(&seen, "slot"), Some(2.0));
    assert_eq!(gauge(&seen, "subscription"), Some(0.0));

    world.clock.advance(Duration::from_mins(59));
    tick(&janitor).await.unwrap();
    assert_eq!(world.objects("s0").len(), 3);
    world.clock.advance(Duration::from_mins(1));
    let ((), dropped) = recorded(async { tick(&janitor).await.unwrap() }).await;
    assert_eq!(world.objects("s0"), Vec::<String>::new());
    assert!(!world.replicator.recorded(&shard("s0"), lost.id));
    for kind in ["publication", "slot", "subscription"] {
        assert_eq!(
            gauge(&dropped, kind),
            Some(0.0),
            "{kind}: dropped in this tick, so not reported"
        );
    }
}

/// The hour counts from the shard's record when it dates the move, so a new holder does not
/// start it again.
#[tokio::test]
async fn the_hour_counts_from_the_record() {
    let world = World::new();
    let lost = world.started(1, MoveStep::Syncing).await;
    world.catalog.forget(lost.id);
    let recorded_at = Some(world.clock.now() - Duration::from_hours(2));
    let janitor = world.janitor("s0");
    assert_eq!(janitor.unknown(lost.id, recorded_at), Verdict::Drop);
    assert_eq!(janitor.unknown(lost.id, None), Verdict::Wait);
}

/// Nothing is dropped while the catalog cannot say whether the move runs, and a sync slot no
/// record explains is reported, not dropped.
#[tokio::test]
async fn an_unreadable_catalog_or_an_unexplained_slot_drops_nothing() {
    let world = World::new();
    let m = world.started(1, MoveStep::Aborted).await;
    *world.catalog.down.lock().unwrap() = true;
    let err = tick(&world.janitor("s0")).await.unwrap_err();
    assert!(err.is(ErrorCode::Unavailable));
    assert_eq!(world.objects("s0").len(), 3);

    // The source side is torn down, then a table-sync slot shows up that no record names.
    *world.catalog.down.lock().unwrap() = false;
    world
        .replicator
        .teardown(&shard("s0"), ReplicationSide::Source, m.id)
        .await
        .unwrap();
    world.replicator.leave_sync_slot(&m, 16_385);
    let ((), seen) = recorded(async { tick(&world.janitor("s0")).await.unwrap() }).await;
    let slots = world.objects("s0");
    assert_eq!(slots.len(), 1, "kept: {slots:?}");
    assert!(slots[0].starts_with("pg_"), "{slots:?}");
    let reported = seen.value(ORPHANED_OBJECTS, &[("shard", "s0"), ("kind", "slot")]);
    assert_eq!(reported, Some(1.0));
}

/// A teardown that fails (a shard down) is retried at the next tick.
#[tokio::test]
async fn a_failed_teardown_is_retried_next_tick() {
    let world = World::new();
    world.started(1, MoveStep::Aborted).await;
    world.replicator.fail_next(ReplicatorOp::Teardown);
    assert!(tick(&world.janitor("s0")).await.is_err());
    assert_eq!(world.objects("s0").len(), 3);
    tick(&world.janitor("s0")).await.unwrap();
    assert_eq!(world.objects("s0"), Vec::<String>::new());
}

/// A teardown that fails on every tick (a privilege error, say) is what the orphaned-objects
/// alert is for: each tick still reports the move's objects, and the other moves are still
/// dropped before the error is returned.
#[tokio::test]
async fn a_teardown_that_keeps_failing_is_reported_and_does_not_stop_the_tick() {
    let world = World::new();
    let stuck = world.started(1, MoveStep::Aborted).await;
    let other = world.started(2, MoveStep::Done).await;
    let janitor = world.janitor("s0");
    for _ in 0..2 {
        // Moves are handled in ID order: the first teardown is `stuck`'s.
        world.replicator.fail_next(ReplicatorOp::Teardown);
        let (result, seen) = recorded(async { tick(&janitor).await }).await;
        assert!(result.unwrap_err().is(ErrorCode::ShardUnavailable));
        let gauge = |kind| seen.value(ORPHANED_OBJECTS, &[("shard", "s0"), ("kind", kind)]);
        assert_eq!(gauge("publication"), Some(1.0), "stuck's publication");
        assert_eq!(gauge("slot"), Some(2.0), "stuck's main and sync slots");
        assert!(world.replicator.recorded(&shard("s0"), stuck.id));
        assert!(!world.replicator.recorded(&shard("s0"), other.id));
    }
}

#[test]
fn it_runs_every_ten_minutes_as_moves_replication_janitor() {
    let world = World::new();
    let janitor = world.janitor("s0");
    assert_eq!(janitor.name(), "moves.replication_janitor");
    assert_eq!(janitor.interval(), Duration::from_mins(10));
}
