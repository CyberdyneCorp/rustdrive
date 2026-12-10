//! What is left of online moves on a shard (phase 9, decisions L9 and L11).
//!
//! - [`ReplicationJanitor`], `moves.replication_janitor`: a per-shard singleton (every 10
//!   minutes, on the shard's own lock, like `tenants.departed_purge`). Each tick lists the
//!   shard's replication objects and records ([`TenantReplicator::list_objects`]) and tears
//!   down this shard's side of every move that no longer runs: finished or aborted in the
//!   catalog, or unknown to it for over an hour (a catalog restored from a backup older than
//!   the move). A running online move's objects are kept, and so is everything while the
//!   catalog cannot be read. Dropping the objects of a move that has not cut over is always
//!   safe (the move aborts; the source still owns the tenant), and after cut-over only the
//!   source's publication and slots are left, which `post_verifying` drops anyway. A
//!   table-sync slot that no record explains is reported, never dropped: the janitor cannot
//!   tell whose it is. `rustdrive_tenant_move_orphaned_objects{shard,kind}` reports what the
//!   tick left without a running move (`kind`: publication, subscription, slot): objects
//!   still within the hour, unexplained slots, and those whose teardown failed (a failure
//!   does not stop the tick, and the gauge is set before the error is returned).
//! - [`OnlineMoveAbort`], for `rustdrive migrate --abort-online-moves` (L9): aborts the moves
//!   a shard records, through the move state machine, so each is torn down on both shards and
//!   its destination emptied; a record of a finished or unknown move is torn down directly. A
//!   move past `cutting_over` cannot abort: the shard stays refused until it finishes.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::Timestamp;
use rustdrive_domain::shard::ShardId;

use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::Clock;
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::tenant_moves::{MoveId, MoveMode, MoveStep, MoveStore, TenantMove};
use crate::ports::tenant_replicator::{
    ObjectKind, ReplicationObject, ReplicationSide, TenantReplicator,
};
use crate::tenancy::moves::Mover;

/// `rustdrive_tenant_move_orphaned_objects{shard,kind}`.
pub const ORPHANED_OBJECTS: &str = "rustdrive_tenant_move_orphaned_objects";
/// Pause between two ticks (L11).
pub const INTERVAL: Duration = Duration::from_mins(10);
/// How long objects of a move the catalog does not know are kept (L11).
pub const UNKNOWN_GRACE: Duration = Duration::from_hours(1);

const KINDS: [ObjectKind; 3] = [
    ObjectKind::Publication,
    ObjectKind::Subscription,
    ObjectKind::Slot,
];

/// One move's objects and record on the shard.
#[derive(Debug, Default)]
struct Found {
    /// From the record, else from the kinds of the objects.
    sides: Vec<ReplicationSide>,
    recorded_at: Option<Timestamp>,
    /// Objects by kind (records not counted).
    objects: BTreeMap<ObjectKind, u64>,
}

impl Found {
    fn add(&mut self, object: &ReplicationObject) {
        let side = object.side.or(match object.kind {
            ObjectKind::Publication | ObjectKind::Slot => Some(ReplicationSide::Source),
            ObjectKind::Subscription => Some(ReplicationSide::Destination),
            ObjectKind::Record => None,
        });
        if let Some(side) = side.filter(|s| !self.sides.contains(s)) {
            self.sides.push(side);
        }
        self.recorded_at = self.recorded_at.or(object.recorded_at);
        if object.kind != ObjectKind::Record {
            *self.objects.entry(object.kind).or_default() += 1;
        }
    }
}

/// What the janitor does with a move's objects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// The move runs: its objects are in use.
    Keep,
    /// Unknown to the catalog for less than [`UNKNOWN_GRACE`].
    Wait,
    Drop,
}

/// What a tick leaves of a move's objects: only what remains counts as orphaned.
#[derive(Debug)]
enum Left {
    /// In use by a running move, or dropped.
    Nothing,
    /// Unknown to the catalog, within [`UNKNOWN_GRACE`].
    Orphaned,
    /// The teardown failed; the objects stay until a later tick.
    Failed(AppError),
}

/// An unfinished online move before `cleanup_pending`: its replication objects are in use.
fn replicating(m: &TenantMove) -> bool {
    m.mode == MoveMode::Online && !m.step.is_finished() && m.step < MoveStep::CleanupPending
}

/// The `moves.replication_janitor` singleton of one shard; see the module documentation.
pub struct ReplicationJanitor {
    replicator: Arc<dyn TenantReplicator>,
    store: Arc<dyn MoveStore>,
    clock: Arc<dyn Clock>,
    shard: ShardId,
    /// When this holder first saw a move the catalog does not know and the shard does not
    /// date (a record carries its own time).
    first_seen: Mutex<HashMap<MoveId, Timestamp>>,
}

impl fmt::Debug for ReplicationJanitor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplicationJanitor")
            .field("shard", &self.shard)
            .finish_non_exhaustive()
    }
}

impl ReplicationJanitor {
    pub const NAME: &'static str = "moves.replication_janitor";

    pub fn new(
        replicator: Arc<dyn TenantReplicator>,
        store: Arc<dyn MoveStore>,
        clock: Arc<dyn Clock>,
        shard: ShardId,
    ) -> Self {
        Self {
            replicator,
            store,
            clock,
            shard,
            first_seen: Mutex::new(HashMap::new()),
        }
    }

    async fn verdict(&self, id: MoveId, found: &Found) -> Result<Verdict, AppError> {
        match self.store.get(id).await? {
            Some(m) if replicating(&m) => Ok(Verdict::Keep),
            Some(_) => Ok(Verdict::Drop),
            None => Ok(self.unknown(id, found.recorded_at)),
        }
    }

    /// A move the catalog does not know: dropped once the shard has held it for
    /// [`UNKNOWN_GRACE`].
    fn unknown(&self, id: MoveId, recorded_at: Option<Timestamp>) -> Verdict {
        let now = self.clock.now();
        let since = recorded_at.unwrap_or_else(|| *self.seen().entry(id).or_insert(now));
        if now - since >= UNKNOWN_GRACE {
            Verdict::Drop
        } else {
            Verdict::Wait
        }
    }

    fn seen(&self) -> std::sync::MutexGuard<'_, HashMap<MoveId, Timestamp>> {
        self.first_seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Applies `id`'s verdict. `None` when the lock was lost before a drop; a catalog read
    /// error is returned as is.
    async fn settle(
        &self,
        id: MoveId,
        found: &Found,
        guard: &mut dyn SingletonGuard,
    ) -> Result<Option<Left>, AppError> {
        match self.verdict(id, found).await? {
            Verdict::Keep => Ok(Some(Left::Nothing)),
            Verdict::Wait => Ok(Some(Left::Orphaned)),
            Verdict::Drop if !guard.still_held().await => Ok(None),
            Verdict::Drop => Ok(Some(match self.drop_move(id, found).await {
                Ok(()) => Left::Nothing,
                Err(err) => Left::Failed(err),
            })),
        }
    }

    async fn drop_move(&self, id: MoveId, found: &Found) -> Result<(), AppError> {
        for side in &found.sides {
            self.replicator.teardown(&self.shard, *side, id).await?;
        }
        tracing::info!(shard = %self.shard, move_id = %id, objects = ?found.objects,
            "replication janitor dropped the objects of a move that no longer runs");
        Ok(())
    }

    fn report(&self, orphaned: &BTreeMap<ObjectKind, u64>) {
        for kind in KINDS {
            let (Some(label), count) = (kind.label(), orphaned.get(&kind).copied()) else {
                continue;
            };
            let shard = self.shard.to_string();
            #[allow(clippy::cast_precision_loss, reason = "a count of objects")]
            metrics::gauge!(ORPHANED_OBJECTS, "shard" => shard, "kind" => label)
                .set(count.unwrap_or(0) as f64);
        }
    }
}

/// The shard's objects by move, and the objects no record explains (by kind).
fn group(objects: &[ReplicationObject]) -> (BTreeMap<MoveId, Found>, BTreeMap<ObjectKind, u64>) {
    let mut moves: BTreeMap<MoveId, Found> = BTreeMap::new();
    let mut unexplained = BTreeMap::new();
    for object in objects {
        match object.move_id {
            Some(id) => moves.entry(id).or_default().add(object),
            None => *unexplained.entry(object.kind).or_default() += 1,
        }
    }
    (moves, unexplained)
}

#[async_trait]
impl SingletonTask for ReplicationJanitor {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        INTERVAL
    }

    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        let objects = self.replicator.list_objects(&self.shard).await?;
        let (moves, mut orphaned) = group(&objects);
        if unexplained_slots(&orphaned) > 0 {
            tracing::warn!(shard = %self.shard,
                "replication janitor found table-sync slots no record explains; drop them by hand");
        }
        self.seen().retain(|id, _| moves.contains_key(id));
        // A failed teardown does not stop the tick: the other moves are still handled and
        // the gauge still reports what is left. A catalog read error or a lost lock does.
        let mut failed = None;
        for (id, found) in &moves {
            let Some(left) = self.settle(*id, found, guard).await? else {
                return Ok(());
            };
            match left {
                Left::Nothing => continue,
                Left::Orphaned => {}
                Left::Failed(err) => {
                    failed.get_or_insert(err);
                }
            }
            for (kind, n) in &found.objects {
                *orphaned.entry(*kind).or_default() += n;
            }
        }
        self.report(&orphaned);
        failed.map_or(Ok(()), Err)
    }

    fn lock_changed(&self, held: bool) {
        if !held {
            self.seen().clear();
            self.report(&BTreeMap::new());
        }
    }
}

fn unexplained_slots(unexplained: &BTreeMap<ObjectKind, u64>) -> u64 {
    unexplained.get(&ObjectKind::Slot).copied().unwrap_or(0)
}

/// `rustdrive migrate --abort-online-moves`; see the module documentation.
pub struct OnlineMoveAbort {
    replicator: Arc<dyn TenantReplicator>,
    store: Arc<dyn MoveStore>,
    mover: Mover,
    /// The pause between two looks at a move another node is aborting.
    poll: Duration,
    /// How long one move may take to abort.
    timeout: Duration,
}

impl fmt::Debug for OnlineMoveAbort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OnlineMoveAbort")
            .field("mover", &self.mover)
            .finish_non_exhaustive()
    }
}

impl OnlineMoveAbort {
    pub fn new(
        replicator: Arc<dyn TenantReplicator>,
        store: Arc<dyn MoveStore>,
        mover: Mover,
        poll: Duration,
        timeout: Duration,
    ) -> Self {
        Self {
            replicator,
            store,
            mover,
            poll,
            timeout,
        }
    }

    /// Aborts (or, finished or unknown, tears down) every move `shard` records, then checks
    /// that the shard records none. Returns the moves handled. 409 `conflict` naming a move
    /// past `cutting_over`, one that did not abort within the timeout, or a record left.
    pub async fn abort_on(&self, shard: &ShardId, by: &str) -> Result<Vec<MoveId>, AppError> {
        let recorded = self.recorded(shard).await?;
        for (id, side) in &recorded {
            match self.store.get(*id).await? {
                Some(m) if replicating(&m) => self.abort(&m, by).await?,
                _ => self.replicator.teardown(shard, *side, *id).await?,
            }
        }
        let left = self.recorded(shard).await?;
        if let Some((id, _)) = left.first() {
            return Err(AppError::conflict(format!(
                "shard {shard} still records online move {id}"
            )));
        }
        Ok(recorded.into_iter().map(|(id, _)| id).collect())
    }

    /// The moves `shard` records, with its side of each.
    async fn recorded(&self, shard: &ShardId) -> Result<Vec<(MoveId, ReplicationSide)>, AppError> {
        let objects = self.replicator.list_objects(shard).await?;
        Ok(objects
            .iter()
            .filter(|o| o.kind == ObjectKind::Record)
            .filter_map(|o| Some((o.move_id?, o.side?)))
            .collect())
    }

    /// Requests `m`'s abort and runs it here (or waits while another node runs it) until the
    /// move is aborted.
    async fn abort(&self, m: &TenantMove, by: &str) -> Result<(), AppError> {
        if !m.step.can_abort() {
            return Err(AppError::conflict(format!(
                "online move {} of tenant {} is {}, past the point where it can abort; let it \
                 finish, then migrate",
                m.id, m.tenant, m.step
            )));
        }
        let reason = format!("aborted by {by} to migrate the shards");
        self.store.request_abort(m.id, &reason, None).await?;
        let deadline = tokio::time::Instant::now() + self.timeout;
        loop {
            if let Err(err) = self.mover.drive(Some(m.id)).await {
                tracing::warn!(move_id = %m.id, error = %err, "the abort step failed; retrying");
            }
            let current = self.store.get(m.id).await?;
            if current.as_ref().is_none_or(|c| c.step == MoveStep::Aborted) {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(AppError::conflict(format!(
                    "online move {} did not abort within {} s",
                    m.id,
                    self.timeout.as_secs()
                )));
            }
            tokio::time::sleep(self.poll).await;
        }
    }
}

#[cfg(test)]
#[path = "replication_janitor_tests.rs"]
mod tests;
