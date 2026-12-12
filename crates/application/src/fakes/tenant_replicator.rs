//! An in-memory replicator: each shard holds publications, subscriptions, slots, its
//! `move_replication` records and the destination's applied-key log, as PostgreSQL and
//! migrations 1200–1206 do. Tests take a shard down, script the subscription's table states,
//! lag and errors, write on the source, apply rows on the destination, make the probe miss a
//! prerequisite, and read what was called.
//!
//! It keeps the port's contract ([`TenantReplicator`]): idempotent start and teardown,
//! teardown of one side while the other is down, markers applied only by an enabled
//! subscription, applied keys only while tracking. `postgres/tests/logical_move.rs`
//! (W2-LOGICAL) proves the same on two PostgreSQL servers.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::ShardId;
use serde_json::Value;

use crate::error::AppError;
use crate::ports::tenant_moves::MoveId;
use crate::ports::tenant_replicator::{
    AppliedKey, AppliedOp, Lsn, ObjectKind, Prerequisite, PrerequisiteCheck, ProbeReport,
    ReplicatedMove, ReplicationObject, ReplicationProgress, ReplicationSide, ReplicationStarted,
    SourceWal, SyncSlot, SyncState, TableSync, TenantReplicator, move_of, replication_name,
};

/// The relation OID of the manifest's first published table; the others follow in order.
pub const FIRST_RELID: u32 = 16_500;

/// The subscriber's system identifier that ends a fake table-sync slot's name.
const SYSID: u64 = 7_000_000_000_000_000_000;

/// The table-sync slot of subscription `oid` for relation `relid`.
fn sync_slot(oid: u32, relid: u32) -> String {
    format!("pg_{oid}_sync_{relid}_{SYSID}")
}

/// The calls [`FakeTenantReplicator`] can be told to fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReplicatorOp {
    Probe,
    Start,
    Progress,
    StartTracking,
    EmitMarker,
    AppliedThrough,
    AppliedKeys,
    Disable,
    Enable,
    Teardown,
    ListObjects,
}

/// A shard's `move_replication` row.
#[derive(Debug, Clone)]
struct Record {
    tenant: TenantId,
    side: ReplicationSide,
    subscription_oid: u32,
    tracking: bool,
}

/// A subscription on a destination shard.
#[derive(Debug, Clone)]
struct Subscription {
    oid: u32,
    enabled: bool,
    tables: BTreeMap<String, SyncState>,
    /// The source position applied and flushed (the replication origin's progress).
    applied: Lsn,
}

/// One shard's replication state.
#[derive(Debug, Default)]
struct Shard {
    down: bool,
    publications: BTreeSet<String>,
    subscriptions: BTreeMap<String, Subscription>,
    slots: BTreeSet<String>,
    /// Slots a walsender holds.
    active_slots: BTreeSet<String>,
    records: BTreeMap<MoveId, Record>,
    applied_keys: BTreeMap<(MoveId, String, String), AppliedKey>,
    /// Tenants holding rows on the shard (`start` refuses a destination holding the tenant).
    tenants_with_rows: BTreeSet<TenantId>,
    missing: BTreeSet<Prerequisite>,
    /// The shard's current WAL position, moved by writes and markers.
    wal: Lsn,
}

#[derive(Debug, Default)]
struct State {
    shards: BTreeMap<ShardId, Shard>,
    failing: BTreeSet<ReplicatorOp>,
    calls: Vec<ReplicatorOp>,
    /// The publication read back differs from the manifest: the reason `start` gives.
    misdefined: Option<String>,
    /// The subscription receives nothing (a stalled or unreachable apply worker).
    stalled: bool,
    /// Lag, retained WAL and errors `progress` reports, besides the tables.
    reported: ReplicationProgress,
    /// The source's WAL rate and slot limit the probe reports.
    source_wal: Option<SourceWal>,
    next_oid: u32,
}

impl State {
    fn shard(&mut self, id: &ShardId) -> &mut Shard {
        self.shards.entry(id.clone()).or_default()
    }

    /// `id`, unless it is down (503 `shard_unavailable`).
    fn reachable(&mut self, id: &ShardId) -> Result<&mut Shard, AppError> {
        let shard = self.shard(id);
        if shard.down {
            return Err(AppError::shard_unavailable());
        }
        Ok(shard)
    }

    /// The source's and destination's current positions, both reachable.
    fn subscription(&mut self, m: &ReplicatedMove) -> Result<&mut Subscription, AppError> {
        self.reachable(&m.to)?
            .subscriptions
            .get_mut(&m.name())
            .ok_or_else(|| AppError::conflict("the move has no subscription"))
    }

    /// An enabled subscription that is not stalled applies everything the source wrote.
    fn catch_up(&mut self, m: &ReplicatedMove) -> Result<(), AppError> {
        let source = self.reachable(&m.from)?.wal;
        let stalled = self.stalled;
        let subscription = self.subscription(m)?;
        if subscription.enabled && !stalled {
            subscription.applied = subscription.applied.max(source);
        }
        Ok(())
    }
}

/// The in-memory replicator; see the module documentation.
#[derive(Debug)]
pub struct FakeTenantReplicator {
    tables: Vec<String>,
    state: Mutex<State>,
}

impl FakeTenantReplicator {
    /// A replicator whose publications hold `tables` (the manifest's published tables).
    pub fn new(tables: &[&str]) -> Self {
        Self {
            tables: tables.iter().map(|t| (*t).to_owned()).collect(),
            state: Mutex::new(State {
                next_oid: 16_384,
                ..State::default()
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records the call; fails it when it was told to.
    fn enter(&self, op: ReplicatorOp) -> Result<MutexGuard<'_, State>, AppError> {
        let mut state = self.state();
        state.calls.push(op);
        if state.failing.remove(&op) {
            return Err(AppError::shard_unavailable());
        }
        Ok(state)
    }

    /// The next call of `op` fails with 503 `shard_unavailable`.
    pub fn fail_next(&self, op: ReplicatorOp) {
        self.state().failing.insert(op);
    }

    pub fn calls(&self) -> Vec<ReplicatorOp> {
        self.state().calls.clone()
    }

    /// Takes `shard` down (`true`) or brings it back.
    pub fn set_down(&self, shard: &ShardId, down: bool) {
        self.state().shard(shard).down = down;
    }

    /// `shard` holds rows of `tenant`.
    pub fn hold_rows(&self, shard: &ShardId, tenant: TenantId) {
        self.state().shard(shard).tenants_with_rows.insert(tenant);
    }

    /// The probe reports `item` missing on `shard`.
    pub fn miss(&self, shard: &ShardId, item: Prerequisite) {
        self.state().shard(shard).missing.insert(item);
    }

    /// The source's WAL rate and slot limit the probe reports (`None`: not measured).
    pub fn set_source_wal(&self, wal: Option<SourceWal>) {
        self.state().source_wal = wal;
    }

    /// The publication read back differs from the manifest by `reason`.
    pub fn misdefine_publication(&self, reason: &str) {
        self.state().misdefined = Some(reason.to_owned());
    }

    /// The subscription stops (`true`) or resumes receiving the source's changes.
    pub fn stall(&self, stalled: bool) {
        self.state().stalled = stalled;
    }

    /// Lag, retained WAL and error counts the next `progress` calls report.
    pub fn report(&self, reported: ReplicationProgress) {
        self.state().reported = reported;
    }

    /// Moves every table of `m`'s subscription to `state`.
    pub fn sync_tables(&self, m: &ReplicatedMove, state: SyncState) {
        let mut guard = self.state();
        if let Some(sub) = guard.shard(&m.to).subscriptions.get_mut(&m.name()) {
            sub.tables.values_mut().for_each(|s| *s = state);
        }
    }

    /// A table-sync worker of `m` was interrupted: its slot of relation `relid`
    /// ([`FIRST_RELID`] onwards) stays on the source, idle.
    pub fn leave_sync_slot(&self, m: &ReplicatedMove, relid: u32) {
        self.hold_sync_slot(m, relid, false);
    }

    /// The table-sync slot of relation `relid` of `m` is on the source, held by a walsender
    /// (`true`: a stopped worker's walsender that has not exited yet) or idle.
    pub fn hold_sync_slot(&self, m: &ReplicatedMove, relid: u32, held: bool) {
        let mut state = self.state();
        let oid = state
            .shard(&m.to)
            .subscriptions
            .get(&m.name())
            .map(|s| s.oid);
        if let Some(oid) = oid {
            let slot = sync_slot(oid, relid);
            let from = state.shard(&m.from);
            from.slots.insert(slot.clone());
            if held {
                from.active_slots.insert(slot);
            } else {
                from.active_slots.remove(&slot);
            }
        }
    }

    /// Moves the table of relation `relid` of `m`'s subscription to `state`.
    pub fn sync_table(&self, m: &ReplicatedMove, relid: u32, state: SyncState) {
        let table = self.table_of(relid);
        let mut guard = self.state();
        if let Some(sub) = guard.shard(&m.to).subscriptions.get_mut(&m.name())
            && let Some(current) = table.and_then(|t| sub.tables.get_mut(t))
        {
            *current = state;
        }
    }

    /// The relation OID of published table `table`.
    fn relid(&self, table: &str) -> u32 {
        let index = self.tables.iter().position(|t| t == table).unwrap_or(0);
        FIRST_RELID + u32::try_from(index).unwrap_or(0)
    }

    fn table_of(&self, relid: u32) -> Option<&str> {
        let index = usize::try_from(relid.checked_sub(FIRST_RELID)?).ok()?;
        self.tables.get(index).map(String::as_str)
    }

    /// A table-sync worker of `m` failed: `disable_on_error` disabled the subscription and the
    /// destination counts one more sync error.
    pub fn stop_sync(&self, m: &ReplicatedMove) {
        let mut state = self.state();
        state.reported.sync_errors += 1;
        if let Some(sub) = state.shard(&m.to).subscriptions.get_mut(&m.name()) {
            sub.enabled = false;
        }
    }

    /// The tenant writes on the source: its WAL moves on.
    pub fn write(&self, m: &ReplicatedMove) {
        self.state().shard(&m.from).wal.0 += 0x100;
    }

    /// The apply worker writes `key` of `table` on the destination: logged only while the
    /// move is tracking there, as the replica trigger of migration 1202 does.
    pub fn apply(&self, m: &ReplicatedMove, table: &str, key: Value, op: AppliedOp) {
        let mut state = self.state();
        let shard = state.shard(&m.to);
        let tracking = shard.records.get(&m.id).is_some_and(|r| r.tracking);
        if tracking {
            let entry = (m.id, table.to_owned(), key.to_string());
            let applied = AppliedKey {
                table: table.to_owned(),
                key,
                op,
            };
            shard.applied_keys.insert(entry, applied);
        }
    }

    /// The names of every replication object on `shard`, sorted.
    pub fn objects(&self, shard: &ShardId) -> Vec<String> {
        let mut state = self.state();
        let s = state.shard(shard);
        let mut names: Vec<String> = s.publications.iter().cloned().collect();
        names.extend(s.subscriptions.keys().cloned());
        names.extend(s.slots.iter().cloned());
        names.sort();
        names
    }

    /// Whether `shard` records its side of move `id`.
    pub fn recorded(&self, shard: &ShardId, id: MoveId) -> bool {
        self.state().shard(shard).records.contains_key(&id)
    }

    fn record(m: &ReplicatedMove, side: ReplicationSide, oid: u32) -> Record {
        Record {
            tenant: m.tenant,
            side,
            subscription_oid: oid,
            tracking: false,
        }
    }

    /// Creates the subscription of `m` on its destination, every table `init`.
    fn subscribe(&self, state: &mut State, m: &ReplicatedMove) -> u32 {
        let oid = state.next_oid;
        state.next_oid += 1;
        let tables = self
            .tables
            .iter()
            .map(|t| (t.clone(), SyncState::Init))
            .collect();
        let subscription = Subscription {
            oid,
            enabled: true,
            tables,
            applied: Lsn(0),
        };
        let to = state.shard(&m.to);
        to.subscriptions.insert(m.name(), subscription);
        to.records
            .insert(m.id, Self::record(m, ReplicationSide::Destination, oid));
        oid
    }
}

/// The probe's checks of `items` on `shard`, `id`.
fn probe_checks(shard: &Shard, id: &ShardId, items: &[Prerequisite]) -> Vec<PrerequisiteCheck> {
    items
        .iter()
        .map(|item| {
            let ok = !shard.missing.contains(item);
            PrerequisiteCheck {
                shard: id.clone(),
                item: *item,
                found: if ok { "ok" } else { "missing" }.to_owned(),
                ok,
            }
        })
        .collect()
}

/// Removes the destination side of `id` from `shard`.
fn drop_destination(shard: &mut Shard, id: MoveId) {
    shard.subscriptions.remove(&replication_name(id));
    shard
        .applied_keys
        .retain(|(move_id, _, _), _| *move_id != id);
    shard.records.remove(&id);
}

/// Removes the source side of `id` from `shard`: main and table-sync slots, publication.
fn drop_source(shard: &mut Shard, id: MoveId) {
    let name = replication_name(id);
    let oid = shard.records.get(&id).map(|r| r.subscription_oid);
    let sync_prefix = oid.map(|oid| format!("pg_{oid}_sync_"));
    let ours =
        |slot: &String| *slot == name || sync_prefix.as_ref().is_some_and(|p| slot.starts_with(p));
    shard.slots.retain(|slot| !ours(slot));
    shard.active_slots.retain(|slot| !ours(slot));
    shard.publications.remove(&name);
    shard.records.remove(&id);
}

/// How `shard` holds slot `name`.
fn slot_use(shard: &Shard, name: &str) -> SyncSlot {
    if shard.active_slots.contains(name) {
        SyncSlot::Active
    } else if shard.slots.contains(name) {
        SyncSlot::Idle
    } else {
        SyncSlot::Absent
    }
}

/// The move of a slot: its own name, or the record whose subscription OID it carries.
fn slot_move(shard: &Shard, slot: &str) -> Option<MoveId> {
    move_of(slot).or_else(|| {
        shard
            .records
            .iter()
            .find(|(_, r)| slot.starts_with(&format!("pg_{}_sync_", r.subscription_oid)))
            .map(|(id, _)| *id)
    })
}

fn object(
    shard: &Shard,
    kind: ObjectKind,
    name: &str,
    move_id: Option<MoveId>,
) -> ReplicationObject {
    let record = move_id.and_then(|id| shard.records.get(&id));
    ReplicationObject {
        kind,
        name: name.to_owned(),
        move_id,
        tenant: record.map(|r| r.tenant),
        side: record.map(|r| r.side),
        recorded_at: None,
    }
}

#[async_trait]
impl TenantReplicator for FakeTenantReplicator {
    async fn probe(&self, from: &ShardId, to: &ShardId) -> Result<ProbeReport, AppError> {
        let mut state = self.enter(ReplicatorOp::Probe)?;
        let mut checks = probe_checks(state.reachable(from)?, from, &Prerequisite::SOURCE);
        checks.extend(probe_checks(
            state.reachable(to)?,
            to,
            &Prerequisite::DESTINATION,
        ));
        Ok(ProbeReport {
            from: from.clone(),
            to: to.clone(),
            checks,
            source_wal: state.source_wal,
        })
    }

    async fn start(&self, m: &ReplicatedMove) -> Result<ReplicationStarted, AppError> {
        let mut state = self.enter(ReplicatorOp::Start)?;
        state.reachable(&m.from)?;
        let to = state.reachable(&m.to)?;
        if let Some(existing) = to.subscriptions.get(&m.name()) {
            let subscription_oid = existing.oid;
            return Ok(ReplicationStarted {
                name: m.name(),
                subscription_oid,
            });
        }
        if to.tenants_with_rows.contains(&m.tenant) {
            return Err(AppError::conflict(format!(
                "shard {} already holds rows of the tenant",
                m.to
            )));
        }
        let from = state.shard(&m.from);
        from.publications.insert(m.name());
        from.records
            .insert(m.id, Self::record(m, ReplicationSide::Source, 0));
        if let Some(reason) = state.misdefined.clone() {
            return Err(AppError::conflict(format!(
                "the publication differs from the manifest: {reason}"
            )));
        }
        let subscription_oid = self.subscribe(&mut state, m);
        let from = state.shard(&m.from);
        from.slots.insert(m.name());
        if let Some(record) = from.records.get_mut(&m.id) {
            record.subscription_oid = subscription_oid;
        }
        Ok(ReplicationStarted {
            name: m.name(),
            subscription_oid,
        })
    }

    async fn progress(&self, m: &ReplicatedMove) -> Result<ReplicationProgress, AppError> {
        let mut state = self.enter(ReplicatorOp::Progress)?;
        let reported = state.reported.clone();
        let sub = state.subscription(m)?.clone();
        let from = state.reachable(&m.from)?;
        let tables = sub
            .tables
            .iter()
            .map(|(table, s)| TableSync {
                table: table.clone(),
                state: *s,
                slot: slot_use(from, &sync_slot(sub.oid, self.relid(table))),
            })
            .collect();
        Ok(ReplicationProgress {
            tables,
            enabled: sub.enabled,
            ..reported
        })
    }

    async fn start_tracking(&self, m: &ReplicatedMove) -> Result<(), AppError> {
        let mut state = self.enter(ReplicatorOp::StartTracking)?;
        let to = state.reachable(&m.to)?;
        let record = to
            .records
            .get_mut(&m.id)
            .ok_or_else(|| AppError::conflict("the destination does not record the move"))?;
        record.tracking = true;
        Ok(())
    }

    async fn emit_marker(&self, m: &ReplicatedMove, _seq: u32) -> Result<Lsn, AppError> {
        let mut state = self.enter(ReplicatorOp::EmitMarker)?;
        let from = state.reachable(&m.from)?;
        from.wal.0 += 0x100;
        Ok(from.wal)
    }

    async fn applied_through(&self, m: &ReplicatedMove, lsn: Lsn) -> Result<bool, AppError> {
        let mut state = self.enter(ReplicatorOp::AppliedThrough)?;
        state.catch_up(m)?;
        Ok(state.subscription(m)?.applied >= lsn)
    }

    async fn applied_keys(&self, m: &ReplicatedMove) -> Result<Vec<AppliedKey>, AppError> {
        let mut state = self.enter(ReplicatorOp::AppliedKeys)?;
        let to = state.reachable(&m.to)?;
        Ok(to
            .applied_keys
            .iter()
            .filter(|((id, _, _), _)| *id == m.id)
            .map(|(_, key)| key.clone())
            .collect())
    }

    async fn disable(&self, m: &ReplicatedMove) -> Result<(), AppError> {
        // Like `ALTER SUBSCRIPTION ... DISABLE`, it does not wait for the apply worker: what
        // was not applied yet stays unapplied until the subscription is enabled again.
        let mut state = self.enter(ReplicatorOp::Disable)?;
        state.subscription(m)?.enabled = false;
        Ok(())
    }

    /// Enabling a disabled subscription first drops the idle table-sync slots of its tables
    /// in `init` or `data`, by their exact names as the adapter does. A slot a walsender still
    /// holds stays: the fake's walsenders exit only when a test releases them.
    async fn enable(&self, m: &ReplicatedMove) -> Result<(), AppError> {
        let mut state = self.enter(ReplicatorOp::Enable)?;
        let sub = state.subscription(m)?.clone();
        if !sub.enabled {
            let from = state.reachable(&m.from)?;
            for (table, _) in sub
                .tables
                .iter()
                .filter(|(_, s)| matches!(s, SyncState::Init | SyncState::Data))
            {
                let slot = sync_slot(sub.oid, self.relid(table));
                if !from.active_slots.contains(&slot) {
                    from.slots.remove(&slot);
                }
            }
        }
        state.subscription(m)?.enabled = true;
        Ok(())
    }

    async fn teardown(
        &self,
        shard: &ShardId,
        side: ReplicationSide,
        id: MoveId,
    ) -> Result<(), AppError> {
        let mut state = self.enter(ReplicatorOp::Teardown)?;
        let shard = state.reachable(shard)?;
        match side {
            ReplicationSide::Destination => drop_destination(shard, id),
            ReplicationSide::Source => drop_source(shard, id),
        }
        Ok(())
    }

    async fn list_objects(&self, shard: &ShardId) -> Result<Vec<ReplicationObject>, AppError> {
        let mut state = self.enter(ReplicatorOp::ListObjects)?;
        let s = state.reachable(shard)?;
        let mut objects: Vec<ReplicationObject> = s
            .publications
            .iter()
            .map(|p| object(s, ObjectKind::Publication, p, move_of(p)))
            .collect();
        objects.extend(
            s.subscriptions
                .keys()
                .map(|n| object(s, ObjectKind::Subscription, n, move_of(n))),
        );
        objects.extend(
            s.slots
                .iter()
                .map(|n| object(s, ObjectKind::Slot, n, slot_move(s, n))),
        );
        objects.extend(
            s.records
                .keys()
                .map(|id| object(s, ObjectKind::Record, &replication_name(*id), Some(*id))),
        );
        Ok(objects)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uuid::Uuid;

    use super::*;
    use crate::ErrorCode;

    const TABLES: &[&str] = &["tenants", "nodes", "events"];

    fn shard(id: &str) -> ShardId {
        ShardId::parse(id).unwrap()
    }

    fn moving(n: u128) -> ReplicatedMove {
        ReplicatedMove {
            id: MoveId(Uuid::from_u128(n)),
            tenant: TenantId::from_uuid(Uuid::from_u128(0xa)),
            from: shard("s0"),
            to: shard("s1"),
        }
    }

    async fn started() -> (FakeTenantReplicator, ReplicatedMove) {
        let replicator = FakeTenantReplicator::new(TABLES);
        let m = moving(1);
        replicator.start(&m).await.unwrap();
        (replicator, m)
    }

    #[tokio::test]
    async fn start_creates_both_sides_once() {
        let (replicator, m) = started().await;
        let again = replicator.start(&m).await.unwrap();
        assert_eq!(again.name, m.name());
        assert_eq!(again.subscription_oid, 16_384, "the same subscription");
        assert_eq!(
            replicator.objects(&m.from),
            [m.name(), m.name()],
            "publication, slot"
        );
        assert_eq!(replicator.objects(&m.to), [m.name()], "subscription");
        assert!(replicator.recorded(&m.from, m.id) && replicator.recorded(&m.to, m.id));
        let progress = replicator.progress(&m).await.unwrap();
        assert_eq!(progress.tables.len(), TABLES.len());
        assert!(progress.enabled && !progress.all_ready());
    }

    #[tokio::test]
    async fn start_refuses_a_destination_holding_the_tenant() {
        let replicator = FakeTenantReplicator::new(TABLES);
        let m = moving(1);
        replicator.hold_rows(&m.to, m.tenant);
        let err = replicator.start(&m).await.unwrap_err();
        assert!(err.is(ErrorCode::Conflict), "{err}");
        assert!(replicator.objects(&m.to).is_empty() && replicator.objects(&m.from).is_empty());
    }

    #[tokio::test]
    async fn start_refuses_a_publication_unlike_the_manifest_before_subscribing() {
        let replicator = FakeTenantReplicator::new(TABLES);
        let m = moving(1);
        replicator.misdefine_publication("table jobs is missing");
        let err = replicator.start(&m).await.unwrap_err();
        assert!(err.is(ErrorCode::Conflict));
        assert!(err.detail().contains("table jobs is missing"), "{err}");
        assert!(replicator.objects(&m.to).is_empty(), "no subscription");
        replicator
            .teardown(&m.from, ReplicationSide::Source, m.id)
            .await
            .unwrap();
        assert_eq!(replicator.objects(&m.from), Vec::<String>::new());
    }

    #[tokio::test]
    async fn syncing_ends_once_every_table_is_ready() {
        let (replicator, m) = started().await;
        replicator.sync_tables(&m, SyncState::Sync);
        assert!(!replicator.progress(&m).await.unwrap().all_ready());
        replicator.sync_tables(&m, SyncState::Ready);
        assert!(replicator.progress(&m).await.unwrap().all_ready());
        replicator.report(ReplicationProgress {
            apply_errors: 1,
            ..ReplicationProgress::default()
        });
        let progress = replicator.progress(&m).await.unwrap();
        assert!(progress.all_ready(), "tables stay");
        assert!(progress.failure().is_some());
    }

    #[tokio::test]
    async fn a_marker_is_applied_only_by_an_enabled_subscription() {
        let (replicator, m) = started().await;
        replicator.write(&m);
        replicator.stall(true);
        let marker = replicator.emit_marker(&m, 1).await.unwrap();
        assert!(
            !replicator.applied_through(&m, marker).await.unwrap(),
            "stalled"
        );
        replicator.stall(false);
        assert!(replicator.applied_through(&m, marker).await.unwrap());

        replicator.disable(&m).await.unwrap();
        replicator.write(&m);
        let later = replicator.emit_marker(&m, 2).await.unwrap();
        assert!(later > marker);
        assert!(
            !replicator.applied_through(&m, later).await.unwrap(),
            "disabled"
        );
        assert!(
            replicator.applied_through(&m, marker).await.unwrap(),
            "applied stays"
        );
        replicator.enable(&m).await.unwrap();
        assert!(replicator.applied_through(&m, later).await.unwrap());

        // Disabling does not wait for the apply worker: a marker not yet applied stays so.
        replicator.stall(true);
        let last = replicator.emit_marker(&m, 3).await.unwrap();
        replicator.disable(&m).await.unwrap();
        replicator.stall(false);
        assert!(
            !replicator.applied_through(&m, last).await.unwrap(),
            "disabled before applying"
        );
        replicator.enable(&m).await.unwrap();
        assert!(replicator.applied_through(&m, last).await.unwrap());
    }

    #[tokio::test]
    async fn applied_keys_are_logged_only_while_tracking() {
        let (replicator, m) = started().await;
        replicator.apply(&m, "nodes", json!({"id": 1}), AppliedOp::Insert);
        assert!(
            replicator.applied_keys(&m).await.unwrap().is_empty(),
            "initial copy"
        );
        replicator.start_tracking(&m).await.unwrap();
        replicator.apply(&m, "nodes", json!({"id": 1}), AppliedOp::Insert);
        replicator.apply(&m, "nodes", json!({"id": 1}), AppliedOp::Update);
        replicator.apply(&m, "events", json!({"seq": 7}), AppliedOp::Insert);
        let keys = replicator.applied_keys(&m).await.unwrap();
        assert_eq!(keys.len(), 2, "one entry per row: {keys:?}");
        assert!(
            keys.iter()
                .any(|k| k.table == "nodes" && k.op == AppliedOp::Update)
        );
    }

    #[tokio::test]
    async fn teardown_works_per_side_with_the_other_side_down() {
        let (replicator, m) = started().await;
        replicator.leave_sync_slot(&m, 16_500);
        replicator.start_tracking(&m).await.unwrap();
        replicator.apply(&m, "nodes", json!({"id": 1}), AppliedOp::Insert);

        replicator.set_down(&m.to, true);
        let err = replicator
            .teardown(&m.to, ReplicationSide::Destination, m.id)
            .await
            .unwrap_err();
        assert!(err.is(ErrorCode::ShardUnavailable), "{err}");
        replicator
            .teardown(&m.from, ReplicationSide::Source, m.id)
            .await
            .unwrap();
        assert!(
            replicator.objects(&m.from).is_empty(),
            "slots and publication"
        );
        assert!(!replicator.recorded(&m.from, m.id));

        replicator.set_down(&m.to, false);
        for _ in 0..2 {
            replicator
                .teardown(&m.to, ReplicationSide::Destination, m.id)
                .await
                .unwrap();
            replicator
                .teardown(&m.from, ReplicationSide::Source, m.id)
                .await
                .unwrap();
        }
        assert_eq!(replicator.objects(&m.to), Vec::<String>::new());
        assert_eq!(replicator.applied_keys(&m).await.unwrap(), Vec::new());
        assert_eq!(replicator.list_objects(&m.to).await.unwrap(), Vec::new());
    }

    #[tokio::test]
    async fn listed_objects_name_their_move_including_sync_slots() {
        let (replicator, m) = started().await;
        replicator.leave_sync_slot(&m, 16_500);
        let other = moving(2);
        replicator.start(&other).await.unwrap();
        let objects = replicator.list_objects(&m.from).await.unwrap();
        let of_m: Vec<_> = objects.iter().filter(|o| o.move_id == Some(m.id)).collect();
        let kinds: BTreeSet<_> = of_m.iter().map(|o| o.kind).collect();
        assert_eq!(
            kinds,
            [
                ObjectKind::Publication,
                ObjectKind::Slot,
                ObjectKind::Record
            ]
            .into()
        );
        let sync = of_m.iter().find(|o| o.name.contains("_sync_")).unwrap();
        assert_eq!(sync.side, Some(ReplicationSide::Source));
        assert_eq!(sync.tenant, Some(m.tenant));
        assert!(objects.iter().all(|o| o.move_id.is_some()));
    }

    #[tokio::test]
    async fn the_probe_names_each_missing_prerequisite() {
        let replicator = FakeTenantReplicator::new(TABLES);
        let m = moving(1);
        let report = replicator.probe(&m.from, &m.to).await.unwrap();
        assert!(report.ready());
        let expected = Prerequisite::SOURCE.len() + Prerequisite::DESTINATION.len();
        assert_eq!(report.checks.len(), expected);
        replicator.miss(&m.from, Prerequisite::WalLevel);
        replicator.miss(&m.to, Prerequisite::ApplyWorkers);
        let report = replicator.probe(&m.from, &m.to).await.unwrap();
        let missing = report.describe_missing();
        assert!(missing.contains("s0: wal_level") && missing.contains("s1: max_logical"));
        replicator.set_down(&m.from, true);
        let err = replicator.probe(&m.from, &m.to).await.unwrap_err();
        assert!(err.is(ErrorCode::ShardUnavailable));
    }

    #[tokio::test]
    async fn a_failing_call_is_unavailable_once() {
        let (replicator, m) = started().await;
        replicator.fail_next(ReplicatorOp::Progress);
        assert!(replicator.progress(&m).await.is_err());
        assert!(replicator.progress(&m).await.is_ok());
        let calls = replicator.calls();
        assert_eq!(calls.first(), Some(&ReplicatorOp::Start));
        assert_eq!(
            calls
                .iter()
                .filter(|c| **c == ReplicatorOp::Progress)
                .count(),
            2
        );
    }
}
