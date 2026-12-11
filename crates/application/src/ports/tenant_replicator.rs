//! The replication plane of an online tenant move (phase 9, decisions L1–L13): a row-filtered
//! publication of the tenant on the source shard, a native subscription on the destination,
//! the probes the move's steps wait on, and the teardown that leaves no replication object
//! behind. A service port, outside any shard transaction: each call opens its own connections
//! (through `database.shards.<id>.move_admin_url`) to the shards it names.
//!
//! The production adapter (`PgTenantReplicator`, `postgres/src/moves/logical/`, W2-LOGICAL)
//! generates the publication from the move manifest (L2, L5); the online steps
//! (`tenancy/moves/online/`, W2-ONLINE) decide when each call runs. The contract, which
//! [`FakeTenantReplicator`](crate::fakes::tenant_replicator::FakeTenantReplicator) keeps too:
//!
//! - Every object is named [`replication_name`] of its move (`rd_move_<32 hex>`), and each
//!   shard records its side of a move in `move_replication` (migration 1200), so a shard
//!   knows its replication objects without the catalog.
//! - [`TenantReplicator::start`] is idempotent: a resumed `preparing` finds what the first
//!   run created. It refuses (409 `conflict`) when the destination already holds a row of the
//!   tenant (L17) or when the publication read back differs from the manifest (L3), before
//!   any subscription exists.
//! - [`TenantReplicator::applied_through`] is true only once the destination applied (and
//!   flushed) everything the source committed up to that position, and never while the
//!   subscription is disabled for a position it had not reached.
//! - [`TenantReplicator::applied_keys`] lists only changes applied while tracking was on
//!   ([`TenantReplicator::start_tracking`], L8): the initial copy is never logged.
//! - [`TenantReplicator::teardown`] works on one side with the other side down, is idempotent,
//!   and leaves no publication, subscription, main slot, table-sync slot or `move_replication`
//!   row of the move on that side (L11).
//! - A shard that cannot be reached is 503 `shard_unavailable`; nothing ever fails open.

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::shard::ShardId;
use rustdrive_domain::{TenantId, Timestamp};
use serde_json::Value;
use uuid::Uuid;

use crate::error::AppError;
use crate::ports::tenant_moves::{MoveId, TenantMove};

/// The prefix of every publication, subscription and slot of a move.
pub const NAME_PREFIX: &str = "rd_move_";

/// The name of move `id`'s publication, subscription and main slot: `rd_move_<32 hex>` (L2).
pub fn replication_name(id: MoveId) -> String {
    format!("{NAME_PREFIX}{}", id.0.simple())
}

/// The move a replication object belongs to, from its name; `None` for any other name.
pub fn move_of(name: &str) -> Option<MoveId> {
    let hex = name.strip_prefix(NAME_PREFIX)?;
    let lower_hex = hex.len() == 32 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !lower_hex {
        return None;
    }
    Uuid::try_parse(hex).ok().map(MoveId)
}

/// What the replicator needs of a move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplicatedMove {
    pub id: MoveId,
    pub tenant: TenantId,
    pub from: ShardId,
    pub to: ShardId,
}

impl ReplicatedMove {
    pub fn of(m: &TenantMove) -> Self {
        Self {
            id: m.id,
            tenant: m.tenant,
            from: m.from.clone(),
            to: m.to.clone(),
        }
    }

    /// [`replication_name`] of the move.
    pub fn name(&self) -> String {
        replication_name(self.id)
    }

    /// The shard holding `side`.
    pub fn shard(&self, side: ReplicationSide) -> &ShardId {
        match side {
            ReplicationSide::Source => &self.from,
            ReplicationSide::Destination => &self.to,
        }
    }
}

/// A shard's part in a move (`move_replication.role`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReplicationSide {
    /// Holds the publication and the slots.
    Source,
    /// Holds the subscription and the applied-key log.
    Destination,
}

impl ReplicationSide {
    pub const ALL: [Self; 2] = [Self::Source, Self::Destination];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Destination => "destination",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == value)
    }
}

/// One item the prerequisites probe checks (L13), named after the setting or object an
/// operator fixes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Prerequisite {
    /// PostgreSQL 16 or later, on both shards.
    ServerVersion,
    /// `wal_level = logical` on the source.
    WalLevel,
    /// Free `max_replication_slots` on the source for the main and table-sync slots.
    ReplicationSlots,
    /// Free `max_wal_senders` on the source.
    WalSenders,
    /// `max_slot_wal_keep_size` bounded and positive (not `-1`, not `0`) on the source (L10).
    WalRetention,
    /// The `rustdrive_replication` role with `REPLICATION` on the source.
    ReplicationRole,
    /// `SELECT` for that role on every published table (migration 1204).
    ReplicationGrants,
    /// `database.shards.<source>.replication_url` configured.
    ReplicationUrl,
    /// `sslmode=verify-full` in it, unless `move.online.allow_insecure_transport` (L12).
    Transport,
    /// Free `max_logical_replication_workers` on the destination.
    ApplyWorkers,
    /// The destination's mover connection may create subscriptions.
    CreateSubscription,
}

impl Prerequisite {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ServerVersion => "server_version",
            Self::WalLevel => "wal_level",
            Self::ReplicationSlots => "max_replication_slots",
            Self::WalSenders => "max_wal_senders",
            Self::WalRetention => "max_slot_wal_keep_size",
            Self::ReplicationRole => "rustdrive_replication role",
            Self::ReplicationGrants => "rustdrive_replication grants",
            Self::ReplicationUrl => "replication_url",
            Self::Transport => "sslmode",
            Self::ApplyWorkers => "max_logical_replication_workers",
            Self::CreateSubscription => "create subscription",
        }
    }

    /// What the probe checks on the source shard.
    pub const SOURCE: [Self; 9] = [
        Self::ServerVersion,
        Self::WalLevel,
        Self::ReplicationSlots,
        Self::WalSenders,
        Self::WalRetention,
        Self::ReplicationRole,
        Self::ReplicationGrants,
        Self::ReplicationUrl,
        Self::Transport,
    ];

    /// What the probe checks on the destination shard.
    pub const DESTINATION: [Self; 3] = [
        Self::ServerVersion,
        Self::ApplyWorkers,
        Self::CreateSubscription,
    ];
}

impl fmt::Display for Prerequisite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One checked prerequisite: what the probe found (a setting's value or a count, never a
/// connection string) and whether it suffices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrerequisiteCheck {
    pub shard: ShardId,
    pub item: Prerequisite,
    pub found: String,
    pub ok: bool,
}

/// The probe's answer for a pair of shards (`rustdrive admin shard check-replication`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeReport {
    /// The source shard: [`Prerequisite::SOURCE`] is checked there.
    pub from: ShardId,
    /// The destination shard: [`Prerequisite::DESTINATION`] is checked there.
    pub to: ShardId,
    pub checks: Vec<PrerequisiteCheck>,
    /// The source's WAL rate and slot limit, for the WAL estimate of `planned` (L10); `None`
    /// when the probe could not measure them.
    pub source_wal: Option<SourceWal>,
}

/// How fast the source writes WAL and how much of it a slot may keep (L10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceWal {
    /// WAL the source writes per second (the whole server: every tenant's writes count, since
    /// the move's slot retains all of it).
    pub bytes_per_second: u64,
    /// `max_slot_wal_keep_size` in bytes; `None` when unbounded (`-1`).
    pub keep_bytes: Option<u64>,
}

impl SourceWal {
    /// Why a replication running `sync` would retain more WAL than `fraction` of the slot
    /// limit (L10); `None` when it fits. A slot limit that is unbounded or 0 never fits (the
    /// probe refuses both anyway).
    pub fn over_budget(&self, sync: Duration, fraction: f64) -> Option<String> {
        let retained = u128::from(self.bytes_per_second) * u128::from(sync.as_secs().max(1));
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a share of a byte count, rounded down"
        )]
        let allowed = self
            .keep_bytes
            .map_or(0, |keep| (keep as f64 * fraction.clamp(0.0, 1.0)) as u128);
        (retained > allowed).then(|| {
            format!(
                "the source writes {} bytes of WAL per second, so a sync estimated at {} s \
                 would retain {retained} bytes, over move.online.max_retained_wal_fraction \
                 ({fraction}) of its max_slot_wal_keep_size ({})",
                self.bytes_per_second,
                sync.as_secs().max(1),
                self.keep_bytes
                    .map_or_else(|| "unbounded".to_owned(), |b| format!("{b} bytes"))
            )
        })
    }
}

impl ProbeReport {
    /// An online move between the two shards is possible: every prerequisite of both sides was
    /// checked and holds. A report lacking a check is not ready (nothing fails open).
    pub fn ready(&self) -> bool {
        self.unchecked().next().is_none() && self.missing().next().is_none()
    }

    pub fn missing(&self) -> impl Iterator<Item = &PrerequisiteCheck> {
        self.checks.iter().filter(|c| !c.ok)
    }

    /// The prerequisites the report holds no check of, with their shard.
    pub fn unchecked(&self) -> impl Iterator<Item = (&ShardId, Prerequisite)> {
        let source = Prerequisite::SOURCE.into_iter().map(|i| (&self.from, i));
        let destination = Prerequisite::DESTINATION.into_iter().map(|i| (&self.to, i));
        source.chain(destination).filter(|(shard, item)| {
            !self
                .checks
                .iter()
                .any(|c| c.shard == **shard && c.item == *item)
        })
    }

    /// Every missing or unchecked prerequisite as `<shard>: <item> (<found>)`, joined by `; `:
    /// the reason an `online` move is refused and `auto` falls back.
    pub fn describe_missing(&self) -> String {
        let missing = self
            .missing()
            .map(|c| format!("{}: {} ({})", c.shard, c.item, c.found));
        let unchecked = self
            .unchecked()
            .map(|(shard, item)| format!("{shard}: {item} (not checked)"));
        missing.chain(unchecked).collect::<Vec<_>>().join("; ")
    }
}

/// What [`TenantReplicator::start`] created, for the move's `replication` record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplicationStarted {
    /// The publication's, subscription's and main slot's name.
    pub name: String,
    /// The subscription's OID on the destination: it names the table-sync slots
    /// (`pg_<oid>_sync_<relid>_<sysid>`) and the replication origin (`pg_<oid>`).
    pub subscription_oid: u32,
}

/// A position in the source's WAL.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Lsn(pub u64);

impl Lsn {
    /// PostgreSQL's `X/Y` text form (two hexadecimal halves).
    pub fn parse(text: &str) -> Option<Self> {
        let (high, low) = text.split_once('/')?;
        let high = u32::from_str_radix(high, 16).ok()?;
        let low = u32::from_str_radix(low, 16).ok()?;
        Some(Self((u64::from(high) << 32) | u64::from(low)))
    }
}

impl fmt::Display for Lsn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:X}/{:X}", self.0 >> 32, self.0 & 0xFFFF_FFFF)
    }
}

/// A table's state in `pg_subscription_rel`: `init`, `data` (copying), `finished` (copied),
/// `sync` (catching up with the apply worker) or `ready`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SyncState {
    Init,
    Data,
    Finished,
    Sync,
    Ready,
}

impl SyncState {
    pub const ALL: [Self; 5] = [
        Self::Init,
        Self::Data,
        Self::Finished,
        Self::Sync,
        Self::Ready,
    ];

    /// The `state` label of `rustdrive_tenant_move_sync_tables`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Init => "init",
            Self::Data => "data",
            Self::Finished => "finished",
            Self::Sync => "sync",
            Self::Ready => "ready",
        }
    }

    /// The state of `pg_subscription_rel.srsubstate`.
    pub fn from_code(code: char) -> Option<Self> {
        match code {
            'i' => Some(Self::Init),
            'd' => Some(Self::Data),
            'f' => Some(Self::Finished),
            's' => Some(Self::Sync),
            'r' => Some(Self::Ready),
            _ => None,
        }
    }
}

/// A table's table-sync slot on the source (`pg_<suboid>_sync_<relid>_<sysid>`, the
/// subscriber's system identifier last): its worker creates it before the copy and drops it
/// when the table reaches `sync`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SyncSlot {
    /// No such slot: the table is `sync` or `ready`, or its worker has not created it yet.
    #[default]
    Absent,
    /// The slot exists and no walsender uses it.
    Idle,
    /// A walsender holds the slot.
    Active,
}

/// One published table, its sync state and its table-sync slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableSync {
    pub table: String,
    pub state: SyncState,
    pub slot: SyncSlot,
}

impl TableSync {
    /// A table in `state` without a table-sync slot.
    pub fn new(table: impl Into<String>, state: SyncState) -> Self {
        Self {
            table: table.into(),
            state,
            slot: SyncSlot::Absent,
        }
    }
}

/// A running move's replication, as the steps and metrics read it (L7, L10, L18).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReplicationProgress {
    pub tables: Vec<TableSync>,
    /// The subscription applies changes (not disabled by an operator, a step or an error).
    pub enabled: bool,
    /// Source WAL not yet confirmed by the subscription.
    pub lag_bytes: u64,
    /// The walsender's `flush_lag`, when it reported one.
    pub lag: Option<Duration>,
    /// WAL held by the move's main and table-sync slots on the source.
    pub retained_wal_bytes: u64,
    /// The source's `max_slot_wal_keep_size`, `None` when unbounded.
    pub max_retained_wal_bytes: Option<u64>,
    /// A slot of the move was invalidated (`wal_status = lost`).
    pub slot_lost: bool,
    pub apply_errors: u64,
    pub sync_errors: u64,
    /// Conflicts counted by `pg_stat_subscription_stats` (PostgreSQL 18 and later).
    pub conflicts: Option<u64>,
}

impl ReplicationProgress {
    /// Every published table is `ready` (the end of `syncing`).
    pub fn all_ready(&self) -> bool {
        !self.tables.is_empty() && self.tables.iter().all(|t| t.state == SyncState::Ready)
    }

    /// A walsender still holds the table-sync slot of a table not yet `ready`. While the
    /// subscription is disabled no worker of it runs, so the holder is a stopped worker's
    /// walsender that has not exited yet (a subscriber lost without a TCP reset keeps it until
    /// `wal_sender_timeout`).
    pub fn sync_slot_held(&self) -> bool {
        self.tables
            .iter()
            .any(|t| t.state != SyncState::Ready && t.slot == SyncSlot::Active)
    }

    /// The tables copied (`finished`) whose table-sync slot is gone: their worker cannot
    /// resume streaming from it, and PostgreSQL neither retries it nor counts an error.
    pub fn copied_without_slot(&self) -> Vec<&str> {
        self.tables
            .iter()
            .filter(|t| t.state == SyncState::Finished && t.slot == SyncSlot::Absent)
            .map(|t| t.table.as_str())
            .collect()
    }

    /// Why the move must abort (L7): a lost slot, an apply or sync error, or a conflict.
    pub fn failure(&self) -> Option<String> {
        if self.slot_lost {
            return Some("a replication slot of the move was invalidated".to_owned());
        }
        let conflicts = self.conflicts.unwrap_or(0);
        let counts = [
            ("apply errors", self.apply_errors),
            ("sync errors", self.sync_errors),
            ("conflicts", conflicts),
        ];
        let seen: Vec<String> = counts
            .iter()
            .filter(|(_, n)| *n > 0)
            .map(|(what, n)| format!("{n} {what}"))
            .collect();
        (!seen.is_empty()).then(|| format!("replication failed: {}", seen.join(", ")))
    }

    /// The share of the source's slot WAL limit the move's slots hold; `None` when unbounded.
    /// A limit of 0 lets a slot keep nothing: infinite, so the move aborts.
    pub fn retained_fraction(&self) -> Option<f64> {
        let limit = self.max_retained_wal_bytes?;
        if limit == 0 {
            return Some(f64::INFINITY);
        }
        #[allow(clippy::cast_precision_loss, reason = "a ratio of byte counts")]
        Some(self.retained_wal_bytes as f64 / limit as f64)
    }
}

/// What a replicated change did to a row (`move_applied_keys.op`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AppliedOp {
    Insert,
    Update,
    Delete,
}

impl AppliedOp {
    pub const ALL: [Self; 3] = [Self::Insert, Self::Update, Self::Delete];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Insert => "insert",
            Self::Update => "update",
            Self::Delete => "delete",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|o| o.as_str() == value)
    }
}

/// A row the destination applied while tracking was on (L8): verification pass 2 compares it
/// with the source.
#[derive(Debug, Clone, PartialEq)]
pub struct AppliedKey {
    pub table: String,
    /// The primary key's columns and values.
    pub key: Value,
    /// The last change applied to the row.
    pub op: AppliedOp,
}

/// The kinds of replication state a shard holds for moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ObjectKind {
    Publication,
    Subscription,
    /// A main (`rd_move_…`) or table-sync (`pg_<oid>_sync_…`) replication slot.
    Slot,
    /// The shard's `move_replication` row: not a PostgreSQL object, and not counted by
    /// `rustdrive_tenant_move_orphaned_objects`.
    Record,
}

impl ObjectKind {
    /// The `kind` label of `rustdrive_tenant_move_orphaned_objects` (`None` for records).
    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::Publication => Some("publication"),
            Self::Subscription => Some("subscription"),
            Self::Slot => Some("slot"),
            Self::Record => None,
        }
    }
}

/// One replication object of a move on a shard (the janitor's work list, L11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplicationObject {
    pub kind: ObjectKind,
    pub name: String,
    /// From the name, or for a table-sync slot from the recorded subscription OID; `None` for
    /// a sync slot no record explains.
    pub move_id: Option<MoveId>,
    /// From the shard's `move_replication` row, when there is one.
    pub tenant: Option<TenantId>,
    pub side: Option<ReplicationSide>,
    /// When the shard recorded the move (`move_replication.created_at`).
    pub recorded_at: Option<Timestamp>,
}

#[async_trait]
pub trait TenantReplicator: Send + Sync + fmt::Debug {
    /// Checks every prerequisite of an online move from `from` to `to` (L13) without changing
    /// anything. 503 `shard_unavailable` when a shard cannot be reached.
    async fn probe(&self, from: &ShardId, to: &ShardId) -> Result<ProbeReport, AppError>;

    /// Records the move on both shards (`move_replication`, under the shared schema lock, L9),
    /// creates the publication on the source, reads it back and compares it with the
    /// manifest, then creates the subscription on the destination (L2, L3). Idempotent. 409
    /// `conflict` when the destination holds a row of the tenant or the publication differs.
    async fn start(&self, m: &ReplicatedMove) -> Result<ReplicationStarted, AppError>;

    /// The subscription's tables, lag, retained WAL and error counts.
    async fn progress(&self, m: &ReplicatedMove) -> Result<ReplicationProgress, AppError>;

    /// Turns on the destination's applied-key log for the move (`tracking`, L8): set when
    /// verification pass 1 starts. Idempotent.
    async fn start_tracking(&self, m: &ReplicatedMove) -> Result<(), AppError>;

    /// Commits, in one source transaction, the move's `move_markers` row `seq` and a
    /// `pg_logical_emit_message` (L8); returns the message's position.
    async fn emit_marker(&self, m: &ReplicatedMove, seq: u32) -> Result<Lsn, AppError>;

    /// Whether the destination applied and flushed everything up to `lsn` (its replication
    /// origin's progress).
    async fn applied_through(&self, m: &ReplicatedMove, lsn: Lsn) -> Result<bool, AppError>;

    /// The rows applied while tracking was on, one entry per row.
    async fn applied_keys(&self, m: &ReplicatedMove) -> Result<Vec<AppliedKey>, AppError>;

    /// Stops the subscription applying changes (`final_sync`). It does not wait for the
    /// subscription to catch up: [`Self::applied_through`] the marker first.
    async fn disable(&self, m: &ReplicatedMove) -> Result<(), AppError>;

    /// Lets the subscription apply changes again: after an unfence (L16), or to restart a
    /// table sync that a worker error stopped (L10). While it is disabled, the table-sync
    /// slots its unfinished tables left on the source are dropped first, so their workers
    /// start the copy over instead of failing on them.
    async fn enable(&self, m: &ReplicatedMove) -> Result<(), AppError>;

    /// Removes move `id`'s replication state on `shard`, which holds `side` of it (L11):
    /// on the destination the subscription (detached from its slot first) and the applied-key
    /// log, on the source the walsender, the main and table-sync slots and the publication;
    /// then the `move_replication` row and the move's `move_markers` rows. Idempotent; works
    /// while the other shard is down.
    async fn teardown(
        &self,
        shard: &ShardId,
        side: ReplicationSide,
        id: MoveId,
    ) -> Result<(), AppError>;

    /// Every replication object and record of a move on `shard`, whatever the catalog says.
    async fn list_objects(&self, shard: &ShardId) -> Result<Vec<ReplicationObject>, AppError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_carry_the_move_id() {
        let id = MoveId(Uuid::from_u128(0x0011_2233_4455_6677_8899_aabb_ccdd_eeff));
        let name = replication_name(id);
        assert_eq!(name, "rd_move_00112233445566778899aabbccddeeff");
        assert!(name.len() <= 63, "a PostgreSQL identifier");
        assert_eq!(move_of(&name), Some(id));
        for other in [
            "rd_move_",
            "rd_move_00112233445566778899AABBCCDDEEFF",
            "rd_move_0011-2233-4455-6677-8899-aabb-cc",
            "pg_16384_sync_16390_7000000000000000000",
            "rd_move_00112233445566778899aabbccddeeff0",
        ] {
            assert_eq!(move_of(other), None, "{other}");
        }
    }

    #[test]
    fn lsns_use_postgres_text_form() {
        let lsn = Lsn::parse("16/B374D848").unwrap();
        assert_eq!(lsn, Lsn(0x16_B374_D848));
        assert_eq!(lsn.to_string(), "16/B374D848");
        assert_eq!(Lsn(0).to_string(), "0/0");
        assert!(Lsn::parse("0/1") < Lsn::parse("1/0"));
        for bad in ["", "16", "x/1", "1/100000000"] {
            assert_eq!(Lsn::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn progress_is_ready_only_with_every_table_ready() {
        let table = |state| TableSync::new("nodes", state);
        let mut p = ReplicationProgress::default();
        assert!(!p.all_ready(), "no table yet");
        p.tables = vec![table(SyncState::Ready), table(SyncState::Sync)];
        assert!(!p.all_ready());
        p.tables[1].state = SyncState::Ready;
        assert!(p.all_ready());
        for (code, state) in ['i', 'd', 'f', 's', 'r'].into_iter().zip(SyncState::ALL) {
            assert_eq!(SyncState::from_code(code), Some(state));
        }
        assert_eq!(SyncState::from_code('x'), None);
    }

    #[test]
    fn table_sync_slots_tell_a_held_slot_and_a_copy_without_its_slot() {
        let table = |name: &str, state, slot| TableSync {
            slot,
            ..TableSync::new(name, state)
        };
        let mut p = ReplicationProgress {
            tables: vec![
                table("a", SyncState::Data, SyncSlot::Idle),
                table("b", SyncState::Finished, SyncSlot::Idle),
                table("c", SyncState::Ready, SyncSlot::Absent),
            ],
            ..ReplicationProgress::default()
        };
        assert!(!p.sync_slot_held());
        assert_eq!(p.copied_without_slot(), Vec::<&str>::new());

        p.tables[0].slot = SyncSlot::Active;
        assert!(p.sync_slot_held());
        p.tables[1].slot = SyncSlot::Absent;
        assert_eq!(p.copied_without_slot(), ["b"]);
        p.tables[1].state = SyncState::Sync;
        assert_eq!(p.copied_without_slot(), Vec::<&str>::new(), "past the copy");
    }

    #[test]
    fn errors_conflicts_and_lost_slots_fail_the_move() {
        let mut p = ReplicationProgress::default();
        assert_eq!(p.failure(), None);
        p.conflicts = Some(0);
        assert_eq!(p.failure(), None, "zero conflicts");
        p.apply_errors = 2;
        p.conflicts = Some(1);
        let reason = p.failure().unwrap();
        assert!(reason.contains("2 apply errors") && reason.contains("1 conflicts"));
        p.slot_lost = true;
        assert!(p.failure().unwrap().contains("invalidated"));
    }

    #[test]
    fn retained_wal_is_a_share_of_the_limit() {
        let mut p = ReplicationProgress {
            retained_wal_bytes: 512,
            ..ReplicationProgress::default()
        };
        assert_eq!(p.retained_fraction(), None, "unbounded");
        p.max_retained_wal_bytes = Some(1024);
        assert_eq!(p.retained_fraction(), Some(0.5));
        p.max_retained_wal_bytes = Some(0);
        assert_eq!(p.retained_fraction(), Some(f64::INFINITY), "a zero limit");
    }

    #[test]
    fn the_wal_a_sync_retains_must_fit_the_share_of_the_slot_limit() {
        let wal = SourceWal {
            bytes_per_second: 1024,
            keep_bytes: Some(1024 * 1000),
        };
        let fraction = 0.5;
        assert_eq!(wal.over_budget(Duration::from_secs(500), fraction), None);
        let reason = wal.over_budget(Duration::from_secs(501), fraction).unwrap();
        assert!(reason.contains("1024 bytes of WAL per second"), "{reason}");
        assert!(reason.contains("513024 bytes"), "{reason}");
        assert!(
            reason.contains("max_retained_wal_fraction (0.5)"),
            "{reason}"
        );
        assert_eq!(
            wal.over_budget(Duration::ZERO, fraction),
            None,
            "a sync counts at least a second"
        );
        let idle = SourceWal {
            bytes_per_second: 0,
            ..wal
        };
        assert_eq!(idle.over_budget(Duration::from_hours(24), fraction), None);
        let unbounded = SourceWal {
            keep_bytes: None,
            ..wal
        };
        assert!(
            unbounded
                .over_budget(Duration::from_secs(1), fraction)
                .unwrap()
                .contains("(unbounded)")
        );
    }

    #[test]
    fn a_report_names_each_missing_prerequisite_with_its_shard() {
        let s0 = ShardId::parse("s0").unwrap();
        let check = |item, found: &str, ok| PrerequisiteCheck {
            shard: s0.clone(),
            item,
            found: found.into(),
            ok,
        };
        let s1 = ShardId::parse("s1").unwrap();
        let mut report = ProbeReport {
            from: s0.clone(),
            to: s1.clone(),
            checks: Prerequisite::SOURCE
                .into_iter()
                .map(|item| check(item, "ok", true))
                .collect(),
            source_wal: None,
        };
        report.checks.extend(
            Prerequisite::DESTINATION
                .into_iter()
                .map(|item| PrerequisiteCheck {
                    shard: s1.clone(),
                    ..check(item, "ok", true)
                }),
        );
        assert!(report.ready(), "{}", report.describe_missing());
        for (item, found) in [
            (Prerequisite::WalLevel, "replica"),
            (Prerequisite::WalRetention, "-1"),
        ] {
            let failed = report.checks.iter_mut().find(|c| c.item == item).unwrap();
            *failed = check(item, found, false);
        }
        assert!(!report.ready());
        assert_eq!(
            report.describe_missing(),
            "s0: wal_level (replica); s0: max_slot_wal_keep_size (-1)"
        );

        // A check that never ran is not a pass: nothing fails open.
        let empty = ProbeReport {
            from: s0.clone(),
            to: s1.clone(),
            checks: Vec::new(),
            source_wal: None,
        };
        assert!(!empty.ready());
        assert!(
            empty
                .describe_missing()
                .contains("s1: create subscription (not checked)")
        );
        report.checks.retain(|c| c.ok);
        report
            .checks
            .retain(|c| c.shard != s1 || c.item != Prerequisite::ServerVersion);
        assert!(!report.ready(), "the destination's version is unchecked");
        assert!(
            report
                .describe_missing()
                .ends_with("s1: server_version (not checked)")
        );
        for side in ReplicationSide::ALL {
            assert_eq!(ReplicationSide::parse(side.as_str()), Some(side));
        }
        for op in AppliedOp::ALL {
            assert_eq!(AppliedOp::parse(op.as_str()), Some(op));
        }
        assert_eq!(ObjectKind::Record.label(), None);
    }
}
