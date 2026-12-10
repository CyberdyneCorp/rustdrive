//! The move state machine on fakes (T16): a move runs to `done`; a mover killed after (or in
//! the middle of) each step is resumed by another node; an abort in each step before cut-over
//! leaves the source active, the destination empty and the placement on the source; a
//! destination outage during the copy, a drain past its timeout, a fence never granted, a
//! tampered copy and a fence over budget abort; an over-budget estimate is refused without
//! `--force`; a second move of a tenant is refused.
//!
//! The catalog's move rows (`Store`) and the shards' residency ([`FakeShards`]) are
//! fakes local to these tests; the rows move through [`FakeTenantMover`] and the placements
//! live in [`FakeTenantDirectory`].

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::shard::{
    Placement, PlacementEpoch, PlacementState, Residency, Shard, ShardId, ShardState,
};
use rustdrive_domain::{OrgId, TenantId, Timestamp};
use serde_json::Value;
use uuid::Uuid;

use super::machine::Progress;
use super::{MoveDeps, MoveSettings, Mover, TenantMoves};
use crate::ErrorCode;
use crate::error::AppError;
use crate::fakes::move_verifier::FakeMoveVerifier;
use crate::fakes::tenant_directory::FakeTenantDirectory;
use crate::fakes::tenant_mover::{FakeTenantMover, MoverOp};
use crate::fakes::tenant_replicator::FakeTenantReplicator;
use crate::fakes::{FakeClock, FakeIds};
use crate::ports::Clock;
use crate::ports::audit_log::ChainHead;
use crate::ports::shard_move_control::{
    DrainStatus, MoveLease, MovedFacts, ShardMoveControl, lease_lost,
};
use crate::ports::tenant_directory::TenantDirectory;
use crate::ports::tenant_mover::{CopiedRows, PurgeProgress, TableChecksum, TenantMover};
use crate::ports::tenant_moves::{MoveId, MoveStep, MoveStore, NewMove, StepChange, TenantMove};

// ---------------------------------------------------------------------------------------------
// Fakes
// ---------------------------------------------------------------------------------------------

type Leases = BTreeMap<MoveId, (String, Timestamp)>;

/// The catalog's `tenant_moves`, with leases on the fake clock. Placements are written to the
/// fake directory.
#[derive(Debug)]
pub(super) struct Store {
    clock: Arc<FakeClock>,
    directory: Arc<FakeTenantDirectory>,
    moves: Mutex<Vec<TenantMove>>,
    leases: Mutex<Leases>,
    /// The next `advance` fails, as if the node died after the step's writes.
    fail_next_advance: Mutex<bool>,
    fail_next_step_change: Mutex<bool>,
}

pub(super) fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Store {
    fn new(clock: Arc<FakeClock>, directory: Arc<FakeTenantDirectory>) -> Self {
        Self {
            clock,
            directory,
            moves: Mutex::default(),
            leases: Mutex::default(),
            fail_next_advance: Mutex::new(false),
            fail_next_step_change: Mutex::new(false),
        }
    }

    fn now(&self) -> Timestamp {
        self.clock.now()
    }

    pub(super) fn fail_next_advance(&self) {
        *locked(&self.fail_next_advance) = true;
    }

    /// Fails the next record of a step's end (not one recorded within a step).
    pub(super) fn fail_next_step_change(&self) {
        *locked(&self.fail_next_step_change) = true;
    }

    fn holds(&self, id: MoveId, owner: &str) -> bool {
        let now = self.now();
        locked(&self.leases)
            .get(&id)
            .is_some_and(|(holder, until)| holder == owner && *until > now)
    }
}

fn lease_free(id: MoveId, owner: &str, now: Timestamp, leases: &Leases) -> bool {
    leases
        .get(&id)
        .is_none_or(|(holder, until)| holder == owner || *until <= now)
}

fn until(now: Timestamp, lease: Duration) -> Timestamp {
    now + lease
}

#[async_trait]
impl MoveStore for Store {
    async fn create(&self, new: &NewMove) -> Result<TenantMove, AppError> {
        let now = self.now();
        let mut moves = locked(&self.moves);
        for m in moves.iter_mut().filter(|m| m.tenant == new.tenant) {
            if m.step == MoveStep::CleanupPending {
                m.step = MoveStep::Done;
                m.finished_at = Some(now);
            }
        }
        if moves
            .iter()
            .any(|m| m.tenant == new.tenant && m.finished_at.is_none())
        {
            return Err(AppError::conflict("the tenant has an unfinished move"));
        }
        let created = TenantMove {
            id: new.id,
            tenant: new.tenant,
            from: new.from.clone(),
            to: new.to.clone(),
            from_epoch: new.from_epoch,
            mode: new.mode,
            verify_mode: new.verify_mode,
            step: MoveStep::Planned,
            force: new.force,
            estimate_seconds: Some(new.estimate_seconds),
            fenced_at: None,
            verification: None,
            replication: None,
            fence_attempts: 0,
            error: None,
            abort_requested: false,
            lease_owner: None,
            started_by: new.started_by.clone(),
            started_at: now,
            step_started_at: now,
            run_after: None,
            finished_at: None,
        };
        moves.push(created.clone());
        Ok(created)
    }

    async fn get(&self, id: MoveId) -> Result<Option<TenantMove>, AppError> {
        Ok(locked(&self.moves).iter().find(|m| m.id == id).cloned())
    }

    async fn latest(&self, tenant: TenantId) -> Result<Option<TenantMove>, AppError> {
        let moves = locked(&self.moves);
        Ok(moves.iter().rev().find(|m| m.tenant == tenant).cloned())
    }

    async fn claim(
        &self,
        id: Option<MoveId>,
        owner: &str,
        lease: Duration,
    ) -> Result<Option<TenantMove>, AppError> {
        let now = self.now();
        let mut leases = locked(&self.leases);
        let mut moves = locked(&self.moves);
        let claimable = moves.iter_mut().find(|m| {
            id.is_none_or(|id| m.id == id)
                && m.finished_at.is_none()
                && m.run_after.is_none_or(|due| due <= now)
                && lease_free(m.id, owner, now, &leases)
        });
        let Some(m) = claimable else {
            return Ok(None);
        };
        leases.insert(m.id, (owner.to_owned(), until(now, lease)));
        m.lease_owner = Some(owner.to_owned());
        Ok(Some(m.clone()))
    }

    async fn renew(&self, id: MoveId, owner: &str, lease: Duration) -> Result<bool, AppError> {
        if !self.holds(id, owner) {
            return Ok(false);
        }
        let now = self.now();
        locked(&self.leases).insert(id, (owner.to_owned(), until(now, lease)));
        Ok(true)
    }

    async fn advance(
        &self,
        id: MoveId,
        owner: &str,
        from: MoveStep,
        change: &StepChange,
    ) -> Result<Option<TenantMove>, AppError> {
        let step_change = change.step.is_some_and(|step| step != from);
        if std::mem::take(&mut *locked(&self.fail_next_advance))
            || (step_change && std::mem::take(&mut *locked(&self.fail_next_step_change)))
        {
            return Err(AppError::unavailable("the catalog is unavailable"));
        }
        if !self.holds(id, owner) {
            return Ok(None);
        }
        let now = self.now();
        let mut moves = locked(&self.moves);
        let Some(m) = moves.iter_mut().find(|m| m.id == id && m.step == from) else {
            return Ok(None);
        };
        let step = change.step.unwrap_or(m.step);
        if m.abort_requested && step != MoveStep::Aborted {
            return Ok(None);
        }
        if m.step != step {
            m.step_started_at = now;
        }
        m.step = step;
        m.fenced_at = if change.unfenced {
            None
        } else {
            m.fenced_at.or(change.fenced_at)
        };
        if let Some(replication) = &change.replication {
            m.replication = Some(replication.clone());
        }
        m.fence_attempts = change.fence_attempts.unwrap_or(m.fence_attempts);
        m.verification = change.verification.clone().or(m.verification.take());
        m.run_after = change.run_after;
        if step.is_finished() {
            m.finished_at = Some(now);
        }
        Ok(Some(m.clone()))
    }

    async fn release(&self, id: MoveId, owner: &str) -> Result<(), AppError> {
        let mut leases = locked(&self.leases);
        if leases.get(&id).is_some_and(|(holder, _)| holder == owner) {
            leases.remove(&id);
            let mut moves = locked(&self.moves);
            if let Some(m) = moves.iter_mut().find(|m| m.id == id) {
                m.lease_owner = None;
            }
        }
        Ok(())
    }

    async fn request_abort(
        &self,
        id: MoveId,
        reason: &str,
        verification: Option<&Value>,
    ) -> Result<TenantMove, AppError> {
        let mut moves = locked(&self.moves);
        let m = moves
            .iter_mut()
            .find(|m| m.id == id)
            .ok_or_else(AppError::not_found)?;
        if m.step == MoveStep::Aborted || m.abort_requested {
            return Ok(m.clone());
        }
        if !m.step.can_abort() {
            return Err(AppError::conflict("the move is past verification"));
        }
        m.abort_requested = true;
        m.error = Some(reason.to_owned());
        if let Some(report) = verification {
            m.verification = Some(report.clone());
        }
        Ok(m.clone())
    }

    async fn release_source(&self, id: MoveId, by: &str) -> Result<Option<TenantMove>, AppError> {
        let now = self.now();
        let mut moves = locked(&self.moves);
        let Some(m) = moves
            .iter_mut()
            .find(|m| m.id == id && super::source_held(m))
        else {
            return Ok(None);
        };
        if let Some(report) = m
            .verification
            .as_mut()
            .and_then(|v| v.get_mut("post_verify"))
            .and_then(Value::as_object_mut)
        {
            report.insert("source_held".into(), Value::Bool(false));
            report.insert("released_by".into(), Value::String(by.to_owned()));
        }
        m.run_after = Some(now);
        Ok(Some(m.clone()))
    }

    async fn unfinished(&self) -> Result<Vec<(MoveStep, u64)>, AppError> {
        let mut counts: BTreeMap<MoveStep, u64> = BTreeMap::new();
        for m in locked(&self.moves)
            .iter()
            .filter(|m| m.finished_at.is_none())
        {
            *counts.entry(m.step).or_default() += 1;
        }
        Ok(counts.into_iter().collect())
    }

    async fn running(&self) -> Result<Vec<TenantMove>, AppError> {
        let moves = locked(&self.moves);
        Ok(moves
            .iter()
            .filter(|m| m.finished_at.is_none())
            .cloned()
            .collect())
    }

    async fn defer(&self, id: MoveId, owner: &str, until: Timestamp) -> Result<(), AppError> {
        if !self.holds(id, owner) {
            return Ok(());
        }
        self.release(id, owner).await?;
        let mut moves = locked(&self.moves);
        if let Some(m) = moves.iter_mut().find(|m| m.id == id) {
            m.run_after = Some(m.run_after.map_or(until, |due| due.max(until)));
        }
        Ok(())
    }

    async fn set_placement(
        &self,
        m: &TenantMove,
        owner: &str,
        shard: &ShardId,
        epoch: PlacementEpoch,
        state: PlacementState,
    ) -> Result<bool, AppError> {
        let finished = self.get(m.id).await?.is_none_or(|m| m.step.is_finished());
        if finished || !self.holds(m.id, owner) {
            return Ok(false);
        }
        let current = self
            .directory
            .placement(m.tenant)
            .await?
            .ok_or_else(AppError::not_found)?;
        let target = (shard.clone(), epoch, state);
        if (current.shard.clone(), current.epoch, current.state) == target {
            return Ok(true);
        }
        if (&current.shard, current.epoch) != (&m.from, m.from_epoch) {
            return Err(AppError::conflict("the placement is not the move's source"));
        }
        self.directory.put_placement(Placement {
            shard: shard.clone(),
            epoch,
            state,
            ..current
        });
        Ok(true)
    }
}

#[derive(Debug, Default)]
pub(super) struct ShardsState {
    pub(super) residency: BTreeMap<(ShardId, TenantId), (Residency, PlacementEpoch)>,
    pub(super) migrations: BTreeMap<ShardId, BTreeSet<i64>>,
    pub(super) drain: BTreeMap<(ShardId, TenantId), DrainStatus>,
    /// Tenants whose job claims are paused, per shard.
    pub(super) claims_paused: BTreeSet<(ShardId, TenantId)>,
    /// Fence attempts that time out, per shard.
    pub(super) busy_locks: BTreeMap<ShardId, u32>,
    pub(super) down: BTreeSet<ShardId>,
    /// One failure of `depart` on this shard.
    fail_depart: BTreeSet<ShardId>,
    pub(super) moved_events: Vec<(ShardId, TenantId, MovedFacts)>,
    pub(super) heads: BTreeMap<(ShardId, TenantId), ChainHead>,
    pub(super) rows: u64,
}

/// Every shard's residency, drain state and `tenant.moved` events. Departures and discarded
/// imports are mirrored into the fake mover, which purges only departed tenants.
#[derive(Debug)]
pub(super) struct FakeShards {
    state: Mutex<ShardsState>,
    mover: Arc<FakeTenantMover>,
}

impl FakeShards {
    pub(super) fn lock(&self) -> MutexGuard<'_, ShardsState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn up(&self, shard: &ShardId) -> Result<MutexGuard<'_, ShardsState>, AppError> {
        let state = self.lock();
        if state.down.contains(shard) {
            return Err(AppError::shard_unavailable());
        }
        Ok(state)
    }

    pub(super) fn residency_of(
        &self,
        shard: &ShardId,
        tenant: TenantId,
    ) -> Option<(Residency, PlacementEpoch)> {
        self.lock().residency.get(&(shard.clone(), tenant)).copied()
    }

    fn set(&self, shard: &ShardId, tenant: TenantId, residency: Residency, epoch: PlacementEpoch) {
        let key = (shard.clone(), tenant);
        self.lock().residency.insert(key, (residency, epoch));
    }
}

/// Renews `lease` as the Postgres adapter does while the residency row is locked.
async fn renewed(lease: &dyn MoveLease) -> Result<(), AppError> {
    if lease.renew().await? {
        Ok(())
    } else {
        Err(lease_lost())
    }
}

fn not_allowed(found: Option<(Residency, PlacementEpoch)>) -> AppError {
    AppError::conflict(format!("residency does not allow this: {found:?}"))
}

#[async_trait]
impl ShardMoveControl for FakeShards {
    async fn migrations(&self, shard: &ShardId) -> Result<BTreeSet<i64>, AppError> {
        let state = self.up(shard)?;
        Ok(state.migrations.get(shard).cloned().unwrap_or_default())
    }

    async fn residency(
        &self,
        shard: &ShardId,
        tenant: TenantId,
    ) -> Result<Option<(Residency, PlacementEpoch)>, AppError> {
        let state = self.up(shard)?;
        Ok(state.residency.get(&(shard.clone(), tenant)).copied())
    }

    async fn begin_import(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        epoch: PlacementEpoch,
        lease: &dyn MoveLease,
    ) -> Result<(), AppError> {
        drop(self.up(shard)?);
        renewed(lease).await?;
        let mut state = self.up(shard)?;
        let key = (shard.clone(), tenant);
        let found = state.residency.get(&key).copied();
        match found {
            None | Some((Residency::Importing | Residency::Departed, _)) => {
                state.residency.insert(key, (Residency::Importing, epoch));
                Ok(())
            }
            _ => Err(not_allowed(found)),
        }
    }

    async fn fence(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        epoch: PlacementEpoch,
        _lock_timeout: Duration,
        lease: &dyn MoveLease,
    ) -> Result<bool, AppError> {
        {
            let mut state = self.up(shard)?;
            if let Some(busy) = state.busy_locks.get_mut(shard).filter(|n| **n > 0) {
                *busy -= 1;
                return Ok(false);
            }
        }
        renewed(lease).await?;
        let mut state = self.up(shard)?;
        let key = (shard.clone(), tenant);
        match state.residency.get(&key).copied() {
            Some((Residency::Active | Residency::Fenced, e)) if e == epoch => {
                state.residency.insert(key, (Residency::Fenced, epoch));
                Ok(true)
            }
            found => Err(not_allowed(found)),
        }
    }

    async fn unfence(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        epoch: PlacementEpoch,
        lease: &dyn MoveLease,
    ) -> Result<(), AppError> {
        drop(self.up(shard)?);
        renewed(lease).await?;
        let mut state = self.up(shard)?;
        let key = (shard.clone(), tenant);
        match state.residency.get(&key).copied() {
            Some((Residency::Fenced | Residency::Active, e)) if e == epoch => {
                state.residency.insert(key, (Residency::Active, epoch));
                Ok(())
            }
            found => Err(not_allowed(found)),
        }
    }

    async fn drain_status(
        &self,
        shard: &ShardId,
        tenant: TenantId,
    ) -> Result<DrainStatus, AppError> {
        let state = self.up(shard)?;
        Ok(state
            .drain
            .get(&(shard.clone(), tenant))
            .copied()
            .unwrap_or_default())
    }

    async fn row_count(
        &self,
        shard: &ShardId,
        _tenant: TenantId,
        _tables: &[String],
    ) -> Result<u64, AppError> {
        Ok(self.up(shard)?.rows)
    }

    async fn audit_head(
        &self,
        shard: &ShardId,
        tenant: TenantId,
    ) -> Result<Option<ChainHead>, AppError> {
        let state = self.up(shard)?;
        Ok(state.heads.get(&(shard.clone(), tenant)).cloned())
    }

    async fn activate(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        facts: &MovedFacts,
        lease: &dyn MoveLease,
    ) -> Result<(), AppError> {
        drop(self.up(shard)?);
        renewed(lease).await?;
        let mut state = self.up(shard)?;
        let key = (shard.clone(), tenant);
        match state.residency.get(&key).copied() {
            Some((Residency::Importing, epoch)) if epoch == facts.epoch => {
                state.residency.insert(key, (Residency::Active, epoch));
                state
                    .moved_events
                    .push((shard.clone(), tenant, facts.clone()));
                Ok(())
            }
            Some((Residency::Active, epoch)) if epoch == facts.epoch => Ok(()),
            found => Err(not_allowed(found)),
        }
    }

    async fn depart(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        epoch: PlacementEpoch,
        lease: &dyn MoveLease,
    ) -> Result<(), AppError> {
        if self.up(shard)?.fail_depart.remove(shard) {
            return Err(AppError::shard_unavailable());
        }
        renewed(lease).await?;
        let mut state = self.up(shard)?;
        let key = (shard.clone(), tenant);
        match state.residency.get(&key).copied() {
            Some((Residency::Fenced | Residency::Departed, e)) if e == epoch => {
                state.residency.insert(key, (Residency::Departed, epoch));
                // The shard served the tenant and left it now: the retention starts here.
                self.mover.set_residency(shard, tenant, Residency::Fenced);
                self.mover.depart(shard, tenant);
                Ok(())
            }
            found => Err(not_allowed(found)),
        }
    }

    async fn pause_claims(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        paused: bool,
    ) -> Result<(), AppError> {
        let mut state = self.up(shard)?;
        let key = (shard.clone(), tenant);
        if paused {
            state.claims_paused.insert(key);
        } else {
            state.claims_paused.remove(&key);
        }
        Ok(())
    }

    async fn discard_import(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        epoch: PlacementEpoch,
        lease: &dyn MoveLease,
    ) -> Result<bool, AppError> {
        drop(self.up(shard)?);
        renewed(lease).await?;
        let mut state = self.up(shard)?;
        let key = (shard.clone(), tenant);
        let discarded = matches!(
            state.residency.get(&key).copied(),
            Some((Residency::Importing | Residency::Departed, e)) if e == epoch
        );
        if discarded {
            state.residency.insert(key, (Residency::Departed, epoch));
            self.mover.depart(shard, tenant);
        }
        Ok(discarded)
    }
}

// ---------------------------------------------------------------------------------------------
// The world
// ---------------------------------------------------------------------------------------------

pub(super) const TABLES: [&str; 4] = ["tenants", "nodes", "events", "audit_log"];

pub(super) struct World {
    pub(super) clock: Arc<FakeClock>,
    pub(super) directory: Arc<FakeTenantDirectory>,
    pub(super) store: Arc<Store>,
    pub(super) shards: Arc<FakeShards>,
    pub(super) mover: Arc<FakeTenantMover>,
    pub(super) replicator: Arc<FakeTenantReplicator>,
    pub(super) verifier: Arc<FakeMoveVerifier>,
    pub(super) deps: MoveDeps,
    pub(super) moves: TenantMoves,
    pub(super) tenant: TenantId,
    pub(super) org: OrgId,
}

fn shard(id: &str) -> ShardId {
    ShardId::parse(id).unwrap()
}

pub(super) fn s0() -> ShardId {
    shard("s0")
}

pub(super) fn s1() -> ShardId {
    shard("s1")
}

pub(super) fn s2() -> ShardId {
    shard("s2")
}

pub(super) fn settings() -> MoveSettings {
    MoveSettings {
        poll: Duration::from_millis(1),
        ..MoveSettings::default()
    }
}

impl World {
    /// Tenant `org-a` active on `s0` at epoch 1 with rows in every table; `s0` and `s1`
    /// active with equal migrations.
    pub(super) fn new() -> Self {
        let clock = Arc::new(FakeClock::default());
        let directory = Arc::new(FakeTenantDirectory::new(Arc::new(FakeIds::default())));
        let mover = Arc::new(FakeTenantMover::new(&TABLES));
        let replicator = Arc::new(FakeTenantReplicator::new(&TABLES));
        let verifier = Arc::new(FakeMoveVerifier::new(mover.clone()));
        let store = Arc::new(Store::new(clock.clone(), directory.clone()));
        let shards = Arc::new(FakeShards {
            state: Mutex::default(),
            mover: mover.clone(),
        });
        let tenant = TenantId::from_uuid(Uuid::from_u128(0xa));
        let org = OrgId::new("org-a");
        for id in [s0(), s1()] {
            directory.add_shard(Shard::open(id.clone()));
            shards
                .lock()
                .migrations
                .insert(id, BTreeSet::from([1, 2, 1108]));
        }
        directory.put_placement(Placement {
            tenant,
            org: org.clone(),
            short_id: rustdrive_domain::shard::short_id_for(tenant),
            shard: s0(),
            epoch: PlacementEpoch::FIRST,
            state: PlacementState::Active,
        });
        shards.set(&s0(), tenant, Residency::Active, PlacementEpoch::FIRST);
        for table in TABLES {
            mover.seed(
                &s0(),
                tenant,
                table,
                &[&format!("{table}-1"), &format!("{table}-2")],
            );
        }
        let head = ChainHead {
            seq: 2,
            hash: vec![7; 32],
        };
        for id in [s0(), s1()] {
            shards.lock().heads.insert((id, tenant), head.clone());
        }
        shards.lock().rows = 8;
        let deps = MoveDeps {
            directory: directory.clone(),
            store: store.clone(),
            control: shards.clone(),
            mover: mover.clone(),
            replicator: replicator.clone(),
            verifier: verifier.clone(),
            clock: clock.clone(),
            ids: Arc::new(FakeIds::default()),
        };
        let commands = TenantMoves::new(deps.clone(), settings());
        Self {
            clock,
            directory,
            store,
            shards,
            mover,
            replicator,
            verifier,
            deps,
            moves: commands,
            tenant,
            org,
        }
    }

    /// The move commands with `mover` copying the rows, and `settings`.
    pub(super) fn moves_with(
        &self,
        mover: Arc<dyn TenantMover>,
        settings: MoveSettings,
    ) -> TenantMoves {
        let deps = MoveDeps {
            mover,
            ..self.deps.clone()
        };
        TenantMoves::new(deps, settings)
    }

    /// Another tenant, `org`, active on `s0` at epoch 1 with rows in every table.
    pub(super) fn add_tenant(&self, n: u128, org: &str) -> (TenantId, OrgId) {
        let tenant = TenantId::from_uuid(Uuid::from_u128(n));
        let org = OrgId::new(org);
        self.directory.put_placement(Placement {
            tenant,
            org: org.clone(),
            short_id: rustdrive_domain::shard::short_id_for(tenant),
            shard: s0(),
            epoch: PlacementEpoch::FIRST,
            state: PlacementState::Active,
        });
        self.shards
            .set(&s0(), tenant, Residency::Active, PlacementEpoch::FIRST);
        for table in TABLES {
            self.mover
                .seed(&s0(), tenant, table, &[&format!("{table}-1")]);
        }
        let head = self.shards.lock().heads[&(s0(), self.tenant)].clone();
        for id in [s0(), s1(), s2()] {
            self.shards.lock().heads.insert((id, tenant), head.clone());
        }
        (tenant, org)
    }

    /// Registers shard `s2`, active with the same migrations.
    pub(super) fn add_s2(&self) {
        self.directory.add_shard(Shard::open(s2()));
        let migrations = self.shards.lock().migrations[&s0()].clone();
        self.shards.lock().migrations.insert(s2(), migrations);
    }

    async fn start(&self) -> TenantMove {
        self.moves
            .start(&self.org, &s1(), false, "operator")
            .await
            .unwrap()
    }

    pub(super) fn node(&self, name: &str) -> Mover {
        self.moves.mover(name)
    }

    pub(super) async fn placement(&self) -> Placement {
        self.directory
            .placement(self.tenant)
            .await
            .unwrap()
            .unwrap()
    }

    pub(super) async fn current(&self, id: MoveId) -> TenantMove {
        self.store.get(id).await.unwrap().unwrap()
    }

    /// Runs `node`'s steps of the claimed `m` until the move is at `target`.
    pub(super) async fn step_until(
        &self,
        node: &Mover,
        mut m: TenantMove,
        target: MoveStep,
    ) -> TenantMove {
        while m.step < target {
            match node.step(&m).await.unwrap() {
                Progress::Continue(next) => m = next,
                other => panic!("stopped at {} with {other:?}", m.step),
            }
        }
        assert_eq!(m.step, target);
        m
    }

    /// Lets every lease expire.
    pub(super) fn expire_leases(&self) {
        self.clock
            .advance(settings().lease + Duration::from_secs(1));
    }

    /// The source owns the tenant again, the placement points there, and the destination holds
    /// nothing of it.
    pub(super) async fn assert_back_on_source(&self) {
        assert_eq!(
            self.shards.residency_of(&s0(), self.tenant),
            Some((Residency::Active, PlacementEpoch::FIRST))
        );
        let placement = self.placement().await;
        assert_eq!(
            (placement.shard, placement.epoch, placement.state),
            (s0(), PlacementEpoch::FIRST, PlacementState::Active)
        );
        for table in TABLES {
            assert_eq!(
                self.mover.rows(&s1(), self.tenant, table),
                Vec::<String>::new(),
                "{table}"
            );
            assert_eq!(
                self.mover.rows(&s0(), self.tenant, table).len(),
                2,
                "{table}"
            );
        }
        assert!(
            !matches!(
                self.shards.residency_of(&s1(), self.tenant),
                Some((
                    Residency::Importing | Residency::Active | Residency::Fenced,
                    _
                ))
            ),
            "the destination does not own the tenant"
        );
        let moved = self.shards.lock().moved_events.clone();
        assert!(moved.iter().all(|(_, t, _)| *t != self.tenant), "{moved:?}");
    }

    /// The tenant lives on `s1` at epoch 2 with every row, the source departed, and one
    /// `tenant.moved` event on `s1`.
    pub(super) async fn assert_moved(&self) {
        let epoch = PlacementEpoch(2);
        assert_eq!(
            self.shards.residency_of(&s1(), self.tenant),
            Some((Residency::Active, epoch))
        );
        assert_eq!(
            self.shards.residency_of(&s0(), self.tenant).map(|r| r.0),
            Some(Residency::Departed)
        );
        let placement = self.placement().await;
        assert_eq!(
            (placement.shard, placement.epoch, placement.state),
            (s1(), epoch, PlacementState::Active)
        );
        for table in TABLES {
            assert_eq!(
                self.mover.rows(&s1(), self.tenant, table),
                self.mover.rows(&s0(), self.tenant, table),
                "{table}"
            );
        }
        let facts = MovedFacts {
            from: s0(),
            to: s1(),
            epoch,
        };
        assert_eq!(
            self.shards.lock().moved_events,
            [(s1(), self.tenant, facts)],
            "exactly one tenant.moved on the destination"
        );
    }
}

/// A singleton lock that stays held.
#[derive(Debug)]
pub(super) struct Held;

#[async_trait]
impl crate::ports::singleton_lock::SingletonGuard for Held {
    async fn still_held(&mut self) -> bool {
        true
    }

    async fn release(self: Box<Self>) -> Result<(), AppError> {
        Ok(())
    }
}

/// The steps a move passes before cut-over, in order.
const ABORTABLE: [MoveStep; 6] = [
    MoveStep::Planned,
    MoveStep::Preparing,
    MoveStep::Fencing,
    MoveStep::Draining,
    MoveStep::Copying,
    MoveStep::Verifying,
];

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_move_cuts_over_then_is_done_after_the_retention() {
    let world = World::new();
    let started = world.start().await;
    assert_eq!(started.step, MoveStep::Planned);
    assert_eq!(started.estimate_seconds, Some(1));

    let rested = world
        .node("a")
        .drive(Some(started.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rested.step, MoveStep::CleanupPending);
    assert!(rested.fenced_at.is_some());
    let report = rested.verification.clone().unwrap();
    assert_eq!(report["tables"].as_array().unwrap().len(), TABLES.len());
    assert_eq!(report["audit_head"]["matches"], true);
    world.assert_moved().await;
    assert_eq!(world.mover.advanced(), [(s0(), s1())]);

    // Not claimable before the retention ends.
    assert!(world.node("b").drive(None).await.unwrap().is_none());
    world.clock.advance(settings().source_retention);
    let done = world.node("b").drive(None).await.unwrap().unwrap();
    assert_eq!(done.step, MoveStep::Done);
    assert!(done.finished_at.is_some());
}

#[tokio::test]
async fn a_mover_killed_after_each_step_is_resumed_by_another_node() {
    for killed_after in &ABORTABLE[1..] {
        let world = World::new();
        let started = world.start().await;
        let a = world.node("a");
        let claimed = a.claim(Some(started.id)).await.unwrap().unwrap();
        world.step_until(&a, claimed, *killed_after).await;
        // `a` dies holding the lease; `b` waits for it to expire.
        assert!(world.node("b").drive(None).await.unwrap().is_none());
        world.expire_leases();
        let rested = world.node("b").drive(None).await.unwrap().unwrap();
        assert_eq!(rested.step, MoveStep::CleanupPending, "{killed_after}");
        world.assert_moved().await;
    }
}

#[tokio::test]
async fn a_mover_killed_inside_each_step_is_resumed_and_the_step_repeats() {
    for killed_in in [&ABORTABLE[..], &[MoveStep::CuttingOver]].concat() {
        let world = World::new();
        let started = world.start().await;
        let a = world.node("a");
        let claimed = a.claim(Some(started.id)).await.unwrap().unwrap();
        let at = world.step_until(&a, claimed, killed_in).await;
        // The step's writes happen, then the node dies before recording it.
        world.store.fail_next_advance();
        assert!(a.step(&at).await.is_err(), "{killed_in}");
        world.expire_leases();
        let rested = world.node("b").drive(None).await.unwrap().unwrap();
        assert_eq!(rested.step, MoveStep::CleanupPending, "{killed_in}");
        world.assert_moved().await;
    }
}

#[tokio::test]
async fn a_node_that_lost_its_lease_writes_nothing() {
    let world = World::new();
    let started = world.start().await;
    let a = world.node("a");
    let claimed = a.claim(Some(started.id)).await.unwrap().unwrap();
    let preparing = world.step_until(&a, claimed, MoveStep::Preparing).await;
    world.expire_leases();
    let b = world.node("b");
    b.claim(None).await.unwrap().unwrap();
    assert_eq!(a.step(&preparing).await.unwrap(), Progress::LeaseLost);
    assert_eq!(world.shards.residency_of(&s1(), world.tenant), None);
    assert_eq!(world.current(started.id).await.step, MoveStep::Preparing);
}

#[tokio::test]
async fn an_abort_in_each_step_before_cut_over_restores_the_source() {
    for step in ABORTABLE {
        let world = World::new();
        let started = world.start().await;
        let a = world.node("a");
        let claimed = a.claim(Some(started.id)).await.unwrap().unwrap();
        world.step_until(&a, claimed, step).await;
        let requested = world.moves.abort(&world.org, "operator").await.unwrap();
        assert!(requested.abort_requested, "{step}");
        let aborted = a.drive(Some(started.id)).await.unwrap().unwrap();
        assert_eq!(aborted.step, MoveStep::Aborted, "{step}");
        assert_eq!(aborted.error.as_deref(), Some("aborted by operator"));
        world.assert_back_on_source().await;
        // A new move of the tenant may start.
        world.start().await;
    }
}

#[tokio::test]
async fn an_abort_is_refused_once_the_move_cuts_over() {
    let world = World::new();
    let started = world.start().await;
    let a = world.node("a");
    let claimed = a.claim(Some(started.id)).await.unwrap().unwrap();
    world.step_until(&a, claimed, MoveStep::CuttingOver).await;
    let err = world.moves.abort(&world.org, "operator").await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
    let rested = a.drive(Some(started.id)).await.unwrap().unwrap();
    assert_eq!(rested.step, MoveStep::CleanupPending);
    world.assert_moved().await;
}

#[tokio::test]
async fn a_destination_outage_during_the_copy_aborts() {
    let world = World::new();
    let started = world.start().await;
    world.mover.fail_next(MoverOp::Copy);
    let aborted = world
        .node("a")
        .drive(Some(started.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted);
    assert!(aborted.error.unwrap().contains("shard_unavailable"));
    world.assert_back_on_source().await;
}

#[tokio::test]
async fn a_destination_down_during_the_abort_is_retried_until_it_is_back() {
    let world = World::new();
    let started = world.start().await;
    let a = world.node("a");
    let claimed = a.claim(Some(started.id)).await.unwrap().unwrap();
    world.step_until(&a, claimed, MoveStep::Copying).await;
    world.shards.lock().down.insert(s1());
    world.moves.abort(&world.org, "operator").await.unwrap();
    assert!(a.drive(Some(started.id)).await.is_err());
    // The tenant has its writes back on the source while the destination is down.
    assert_eq!(
        world.shards.residency_of(&s0(), world.tenant),
        Some((Residency::Active, PlacementEpoch::FIRST))
    );
    let placement = world.placement().await;
    assert_eq!(
        (placement.shard, placement.state),
        (s0(), PlacementState::Active)
    );
    // The move backs off: nobody claims it again before `retry_after`, and it is still
    // aborting.
    let stuck = world.current(started.id).await;
    assert_eq!((stuck.step, stuck.lease_owner), (MoveStep::Copying, None));
    assert!(stuck.abort_requested);
    assert!(world.node("b").drive(None).await.unwrap().is_none());
    world.clock.advance(settings().retry_after);
    assert!(world.node("b").drive(None).await.is_err(), "still down");
    world.shards.lock().down.remove(&s1());
    world.clock.advance(settings().retry_after);
    let aborted = world.node("b").drive(None).await.unwrap().unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted);
    world.assert_back_on_source().await;
}

#[tokio::test]
async fn a_node_whose_lease_expired_cannot_undo_a_later_move() {
    let world = World::new();
    let first = world.start().await;
    let a = world.node("a");
    let claimed = a.claim(Some(first.id)).await.unwrap().unwrap();
    world.step_until(&a, claimed, MoveStep::Copying).await;
    world.moves.abort(&world.org, "operator").await.unwrap();
    let stale = world.current(first.id).await;
    // `a` stalls past its lease; `b` finishes the abort and fences the tenant for a new move
    // from the same shard at the same epoch.
    world.expire_leases();
    let b = world.node("b");
    let aborted = b.drive(Some(first.id)).await.unwrap().unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted);
    let second = world.start().await;
    let claimed = b.claim(Some(second.id)).await.unwrap().unwrap();
    world.step_until(&b, claimed, MoveStep::Draining).await;

    // `a` resumes its abort of the first move: it writes nothing.
    assert_eq!(a.step(&stale).await.unwrap(), Progress::LeaseLost);
    assert_eq!(
        world.shards.residency_of(&s0(), world.tenant),
        Some((Residency::Fenced, PlacementEpoch::FIRST))
    );
    assert_eq!(world.placement().await.state, PlacementState::Moving);
    assert_eq!(
        world.shards.residency_of(&s1(), world.tenant),
        Some((Residency::Importing, PlacementEpoch(2)))
    );
    let rested = b.drive(Some(second.id)).await.unwrap().unwrap();
    assert_eq!(rested.step, MoveStep::CleanupPending);
    world.assert_moved().await;
}

#[tokio::test]
async fn a_placement_write_from_elsewhere_is_refused() {
    let world = World::new();
    let started = world.start().await;
    let a = world.node("a");
    let claimed = a.claim(Some(started.id)).await.unwrap().unwrap();
    let fencing = world.step_until(&a, claimed, MoveStep::Fencing).await;
    let moving = (s0(), PlacementEpoch::FIRST, PlacementState::Moving);
    assert!(
        !world
            .store
            .set_placement(&fencing, "b", &moving.0, moving.1, moving.2)
            .await
            .unwrap(),
        "not the lease holder"
    );
    // Someone else moved the placement meanwhile: the move refuses to overwrite it.
    let mut elsewhere = world.placement().await;
    elsewhere.shard = s1();
    world.directory.put_placement(elsewhere);
    let err = world
        .store
        .set_placement(&fencing, "a", &moving.0, moving.1, moving.2)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
}

#[tokio::test]
async fn a_job_running_past_the_drain_timeout_aborts() {
    let world = World::new();
    let busy = DrainStatus {
        running_jobs: 1,
        ..DrainStatus::default()
    };
    world.shards.lock().drain.insert((s0(), world.tenant), busy);
    let started = world.start().await;
    let a = world.node("a");
    let claimed = a.claim(Some(started.id)).await.unwrap().unwrap();
    let draining = world.step_until(&a, claimed, MoveStep::Draining).await;
    assert!(matches!(
        a.step(&draining).await.unwrap(),
        Progress::Wait(_)
    ));
    // The tenant is fenced meanwhile.
    assert_eq!(
        world.shards.residency_of(&s0(), world.tenant).map(|r| r.0),
        Some(Residency::Fenced)
    );
    assert_eq!(world.placement().await.state, PlacementState::Moving);
    world.clock.advance(settings().drain_timeout);
    let aborted = a.drive(Some(started.id)).await.unwrap().unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted);
    let error = aborted.error.unwrap();
    assert!(
        error.contains("drain timed out") && error.contains("1 running jobs"),
        "{error}"
    );
    world.assert_back_on_source().await;
}

#[tokio::test]
async fn a_drain_that_finishes_lets_the_copy_start() {
    let world = World::new();
    let busy = DrainStatus {
        unchained_events: 3,
        ..DrainStatus::default()
    };
    world.shards.lock().drain.insert((s0(), world.tenant), busy);
    let started = world.start().await;
    let a = world.node("a");
    let claimed = a.claim(Some(started.id)).await.unwrap().unwrap();
    let draining = world.step_until(&a, claimed, MoveStep::Draining).await;
    assert!(matches!(
        a.step(&draining).await.unwrap(),
        Progress::Wait(_)
    ));
    assert_eq!(world.mover.calls(), [], "nothing copied before the drain");
    world.shards.lock().drain.clear();
    let rested = a.drive(Some(started.id)).await.unwrap().unwrap();
    assert_eq!(rested.step, MoveStep::CleanupPending);
}

/// Pending outbox entries the control reports (it counts them only when a relay delivers
/// them) hold the move until the drain timeout.
#[tokio::test]
async fn reported_pending_outbox_entries_hold_the_drain() {
    let world = World::new();
    let pending = DrainStatus {
        pending_outbox: 4,
        ..DrainStatus::default()
    };
    world
        .shards
        .lock()
        .drain
        .insert((s0(), world.tenant), pending);
    let started = world.start().await;
    let a = world.node("a");
    let claimed = a.claim(Some(started.id)).await.unwrap().unwrap();
    let draining = world.step_until(&a, claimed, MoveStep::Draining).await;
    assert!(matches!(
        a.step(&draining).await.unwrap(),
        Progress::Wait(_)
    ));
    world.clock.advance(settings().drain_timeout);
    let aborted = a.drive(Some(started.id)).await.unwrap().unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted);
    let error = aborted.error.unwrap();
    assert!(error.contains("4 pending outbox entries"), "{error}");
}

#[tokio::test]
async fn a_move_back_within_the_retention_is_refused_before_the_fence() {
    let world = World::new();
    let first = world.start().await;
    world
        .node("a")
        .drive(Some(first.id))
        .await
        .unwrap()
        .unwrap();
    world.clock.advance(settings().source_retention);
    world.node("a").drive(Some(first.id)).await.unwrap();
    let calls = world.mover.calls().len();

    // The shard's own departure time counts, not the move's: `s0` keeps the tenant's rows
    // until its retention ends.
    let err = world
        .moves
        .start(&world.org, &s0(), false, "operator")
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
    assert!(err.detail().contains("cannot move back yet"), "{err:?}");
    assert_eq!(
        world.shards.residency_of(&s1(), world.tenant),
        Some((Residency::Active, PlacementEpoch(2))),
        "nothing fenced"
    );
    assert_eq!(world.mover.calls().len(), calls, "nothing copied");

    world.mover.pass_time(settings().source_retention);
    let back = world
        .moves
        .start(&world.org, &s0(), false, "operator")
        .await
        .unwrap();
    let rested = world.node("a").drive(Some(back.id)).await.unwrap().unwrap();
    assert_eq!(rested.step, MoveStep::CleanupPending);
}

#[tokio::test]
async fn a_fence_lock_never_granted_aborts() {
    let world = World::new();
    world.shards.lock().busy_locks.insert(s0(), 3);
    let started = world.start().await;
    let aborted = world
        .node("a")
        .drive(Some(started.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted);
    assert!(
        aborted
            .error
            .unwrap()
            .contains("fence lock was not granted")
    );
    world.assert_back_on_source().await;
}

#[tokio::test]
async fn a_fence_lock_granted_on_a_later_attempt_fences() {
    let world = World::new();
    world.shards.lock().busy_locks.insert(s0(), 2);
    let started = world.start().await;
    let rested = world
        .node("a")
        .drive(Some(started.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rested.step, MoveStep::CleanupPending);
}

#[tokio::test]
async fn a_tampered_copy_fails_verification_naming_the_table() {
    let world = World::new();
    let started = world.start().await;
    let a = world.node("a");
    let claimed = a.claim(Some(started.id)).await.unwrap().unwrap();
    world.step_until(&a, claimed, MoveStep::Verifying).await;
    world
        .mover
        .seed(&s1(), world.tenant, "nodes", &["nodes-1", "tampered"]);
    let aborted = a.drive(Some(started.id)).await.unwrap().unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted);
    assert_eq!(aborted.error.as_deref(), Some("verification failed: nodes"));
    let report = aborted.verification.unwrap();
    let nodes = &report["tables"][1];
    assert_eq!(
        (nodes["table"].as_str(), nodes["matches"].as_bool()),
        (Some("nodes"), Some(false))
    );
    world.assert_back_on_source().await;
}

#[tokio::test]
async fn a_different_audit_head_fails_verification() {
    let world = World::new();
    let other = ChainHead {
        seq: 1,
        hash: vec![1; 32],
    };
    world
        .shards
        .lock()
        .heads
        .insert((s1(), world.tenant), other);
    let started = world.start().await;
    let aborted = world
        .node("a")
        .drive(Some(started.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        aborted.error.as_deref(),
        Some("verification failed: audit chain head")
    );
    world.assert_back_on_source().await;
}

#[tokio::test]
async fn a_fence_over_the_budget_aborts_unless_forced() {
    for force in [false, true] {
        let world = World::new();
        let started = world
            .moves
            .start(&world.org, &s1(), force, "operator")
            .await
            .unwrap();
        let a = world.node("a");
        let claimed = a.claim(Some(started.id)).await.unwrap().unwrap();
        world.step_until(&a, claimed, MoveStep::Copying).await;
        // The copy outlasts the budget (and `a` renews its lease meanwhile).
        world
            .clock
            .advance(settings().max_fenced + Duration::from_secs(1));
        let ended = a.drive(Some(started.id)).await.unwrap().unwrap();
        if force {
            assert_eq!(ended.step, MoveStep::CleanupPending);
        } else {
            assert_eq!(ended.step, MoveStep::Aborted);
            assert!(
                ended
                    .error
                    .unwrap()
                    .contains("over move.max_fenced_seconds")
            );
            world.assert_back_on_source().await;
        }
    }
}

#[tokio::test]
async fn an_estimate_over_the_budget_is_refused_without_force() {
    let world = World::new();
    world.shards.lock().rows = 10_000_000;
    let err = world
        .moves
        .start(&world.org, &s1(), false, "operator")
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
    assert!(err.detail().contains("--force"), "{}", err.detail());
    assert!(world.moves.status(&world.org).await.unwrap().is_none());
    let forced = world
        .moves
        .start(&world.org, &s1(), true, "operator")
        .await
        .unwrap();
    assert_eq!(forced.estimate_seconds, Some(1500));
    assert!(forced.force);
}

#[tokio::test]
async fn start_checks_the_shards_and_the_tenant() {
    let world = World::new();
    let start = |to: ShardId| {
        let moves = world.moves.clone();
        let org = world.org.clone();
        async move { moves.start(&org, &to, false, "operator").await }
    };
    assert_eq!(
        start(s0()).await.unwrap_err().code(),
        ErrorCode::InvalidRequest
    );
    assert_eq!(
        start(shard("s9")).await.unwrap_err().code(),
        ErrorCode::Conflict
    );
    world
        .shards
        .lock()
        .migrations
        .get_mut(&s1())
        .unwrap()
        .insert(1109);
    let err = start(s1()).await.unwrap_err();
    assert!(
        err.detail().contains("different migrations"),
        "{}",
        err.detail()
    );
    world
        .shards
        .lock()
        .migrations
        .get_mut(&s1())
        .unwrap()
        .remove(&1109);
    world.directory.add_shard(Shard {
        state: ShardState::Draining,
        ..Shard::open(s1())
    });
    assert_eq!(start(s1()).await.unwrap_err().code(), ErrorCode::Conflict);
    world.directory.add_shard(Shard::open(s1()));
    world.shards.set(
        &s0(),
        world.tenant,
        Residency::Fenced,
        PlacementEpoch::FIRST,
    );
    assert_eq!(start(s1()).await.unwrap_err().code(), ErrorCode::Conflict);
    let unknown = world
        .moves
        .start(&OrgId::new("nobody"), &s1(), false, "op")
        .await;
    assert_eq!(unknown.unwrap_err().code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn a_second_move_of_the_tenant_is_refused() {
    let world = World::new();
    world.start().await;
    let err = world
        .moves
        .start(&world.org, &s1(), false, "operator")
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
}

#[tokio::test]
async fn a_failed_check_at_run_time_aborts_before_anything_changed() {
    let world = World::new();
    let started = world.start().await;
    world.directory.add_shard(Shard {
        state: ShardState::Retired,
        ..Shard::open(s1())
    });
    let aborted = world
        .node("a")
        .drive(Some(started.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted);
    assert!(aborted.error.unwrap().contains("not an active shard"));
    assert_eq!(world.mover.calls(), []);
    world.assert_back_on_source().await;
}

#[tokio::test]
async fn cut_over_repeats_until_every_write_is_recorded() {
    let world = World::new();
    world.shards.lock().fail_depart.insert(s0());
    let started = world.start().await;
    let a = world.node("a");
    let err = a.drive(Some(started.id)).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::ShardUnavailable);
    let stuck = world.current(started.id).await;
    assert_eq!(
        (stuck.step, stuck.abort_requested),
        (MoveStep::CuttingOver, false)
    );
    world.expire_leases();
    let rested = world.node("b").drive(None).await.unwrap().unwrap();
    assert_eq!(rested.step, MoveStep::CleanupPending);
    world.assert_moved().await;
}

#[tokio::test]
async fn a_moved_tenant_can_move_back() {
    let world = World::new();
    let first = world.start().await;
    world
        .node("a")
        .drive(Some(first.id))
        .await
        .unwrap()
        .unwrap();
    // `s0` keeps the tenant's rows for the retention after it left.
    world.mover.pass_time(settings().source_retention);
    let back = world
        .moves
        .start(&world.org, &s0(), false, "operator")
        .await
        .unwrap();
    assert_eq!(world.current(first.id).await.step, MoveStep::Done);
    assert_eq!(back.from_epoch, PlacementEpoch(2));
    let rested = world.node("a").drive(Some(back.id)).await.unwrap().unwrap();
    assert_eq!(rested.step, MoveStep::CleanupPending);
    assert_eq!(
        world.shards.residency_of(&s0(), world.tenant),
        Some((Residency::Active, PlacementEpoch(3)))
    );
    assert_eq!(world.placement().await.shard, s0());
}

#[tokio::test]
async fn the_mover_singleton_runs_every_claimable_move() {
    use crate::jobs::SingletonTask;

    let world = World::new();
    let started = world.start().await;
    let task = super::MoverTask::new(world.node("worker"), Duration::from_secs(5));
    assert_eq!(task.name(), "tenants.mover");
    task.tick(&mut Held).await.unwrap();
    assert_eq!(
        world.current(started.id).await.step,
        MoveStep::CleanupPending
    );
    assert_eq!(
        world.store.unfinished().await.unwrap(),
        [(MoveStep::CleanupPending, 1)]
    );
}

#[tokio::test]
async fn status_reports_the_newest_move() {
    let world = World::new();
    assert!(world.moves.status(&world.org).await.unwrap().is_none());
    let started = world.start().await;
    let status = world.moves.status(&world.org).await.unwrap().unwrap();
    assert_eq!((status.id, status.step), (started.id, MoveStep::Planned));
    assert!(
        world
            .moves
            .status(&OrgId::new("nobody"))
            .await
            .unwrap()
            .is_none()
    );
    let none = world.moves.abort(&OrgId::new("nobody"), "op").await;
    assert_eq!(none.unwrap_err().code(), ErrorCode::NotFound);
}

/// A copy that takes `per_table` of the fake clock per table.
#[derive(Debug)]
struct SlowCopy {
    inner: Arc<FakeTenantMover>,
    clock: Arc<FakeClock>,
    per_table: Duration,
}

#[async_trait]
impl TenantMover for SlowCopy {
    fn tables(&self) -> Vec<String> {
        self.inner.tables()
    }

    async fn copy_table(
        &self,
        from: &ShardId,
        to: &ShardId,
        tenant: TenantId,
        table: &str,
    ) -> Result<CopiedRows, AppError> {
        self.clock.advance(self.per_table);
        self.inner.copy_table(from, to, tenant, table).await
    }

    async fn checksum(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        table: &str,
    ) -> Result<TableChecksum, AppError> {
        self.inner.checksum(shard, tenant, table).await
    }

    async fn advance_sequences(&self, from: &ShardId, to: &ShardId) -> Result<(), AppError> {
        self.inner.advance_sequences(from, to).await
    }

    async fn may_receive(&self, shard: &ShardId, tenant: TenantId) -> Result<bool, AppError> {
        self.inner.may_receive(shard, tenant).await
    }

    async fn departed(&self, shard: &ShardId) -> Result<Vec<TenantId>, AppError> {
        self.inner.departed(shard).await
    }

    async fn purge_departed(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        batch_rows: u32,
    ) -> Result<PurgeProgress, AppError> {
        self.inner.purge_departed(shard, tenant, batch_rows).await
    }
}

#[tokio::test]
async fn a_copy_that_outlasts_the_budget_aborts_before_the_next_table() {
    let world = World::new();
    // Each table takes most of a lease (renewed before each), and two take longer than the
    // budget.
    let settings = MoveSettings {
        max_fenced: Duration::from_secs(100),
        ..settings()
    };
    let slow = SlowCopy {
        inner: world.mover.clone(),
        clock: world.clock.clone(),
        per_table: Duration::from_secs(55),
    };
    let moves = world.moves_with(Arc::new(slow), settings);
    let started = moves
        .start(&world.org, &s1(), false, "operator")
        .await
        .unwrap();
    let aborted = moves
        .mover("a")
        .drive(Some(started.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted);
    let error = aborted.error.unwrap();
    assert!(error.contains("over move.max_fenced_seconds"), "{error}");
    let copies = world
        .mover
        .calls()
        .into_iter()
        .filter(|op| *op == MoverOp::Copy)
        .count();
    assert_eq!(copies, 2, "the remaining tables were not copied");
    assert_eq!(world.mover.advanced(), [], "nor the sequences advanced");
    world.assert_back_on_source().await;
}

#[tokio::test]
async fn a_build_that_cannot_copy_refuses_the_move_before_anything_changes() {
    let world = World::new();
    let moves = world.moves_with(Arc::new(FakeTenantMover::new(&[])), settings());
    let err = moves
        .start(&world.org, &s1(), false, "operator")
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    assert!(err.detail().contains("not available in this build"));
    assert!(world.moves.status(&world.org).await.unwrap().is_none());
    world.assert_back_on_source().await;
}

#[tokio::test]
async fn a_move_whose_step_keeps_failing_does_not_hold_up_the_others() {
    use crate::jobs::SingletonTask;

    let world = World::new();
    world.add_s2();
    let (_, other) = world.add_tenant(0xb, "org-b");
    // The first move's abort keeps failing: its destination is down.
    let stuck = world.start().await;
    let a = world.node("a");
    let claimed = a.claim(Some(stuck.id)).await.unwrap().unwrap();
    world.step_until(&a, claimed, MoveStep::Copying).await;
    world.moves.abort(&world.org, "operator").await.unwrap();
    world.shards.lock().down.insert(s1());
    world.expire_leases();
    let second = world
        .moves
        .start(&other, &s2(), false, "operator")
        .await
        .unwrap();

    let task = super::MoverTask::new(world.node("worker"), Duration::from_secs(5));
    task.tick(&mut Held).await.unwrap();
    assert_eq!(
        world.current(second.id).await.step,
        MoveStep::CleanupPending
    );
    let first = world.current(stuck.id).await;
    assert_eq!(
        (first.step, first.abort_requested),
        (MoveStep::Copying, true)
    );
    // Its tenant is writable on the source meanwhile.
    assert_eq!(
        world.shards.residency_of(&s0(), world.tenant),
        Some((Residency::Active, PlacementEpoch::FIRST))
    );

    world.shards.lock().down.remove(&s1());
    world.clock.advance(settings().retry_after);
    task.tick(&mut Held).await.unwrap();
    assert_eq!(world.current(stuck.id).await.step, MoveStep::Aborted);
    world.assert_back_on_source().await;
}
