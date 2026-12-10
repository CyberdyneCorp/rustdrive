//! An in-memory mover: each shard is a map of `(tenant, table)` to row texts. Tests seed rows,
//! set residencies, let time pass, make the next call of an operation fail, and read what was
//! called.
//!
//! It keeps the Postgres adapter's contract (`postgres/tests/tenant_copy.rs` runs the same
//! cases on both):
//!
//! - residency is recorded as migration 1121 does: whether the shard ever served the tenant
//!   (`active` or `fenced`), and when it last left (`fenced` -> `departed`);
//! - [`TenantMover::purge_departed`] and [`TenantMover::departed`] apply [`purgeable`] with
//!   the fake's retention;
//! - a table of a copy group ([`FakeTenantMover::grouped`]) is copied with its group's first
//!   table and reports its rows on the destination when copied on its own, and the copy of the
//!   first table clears every table of the tenant on the destination;
//! - with [`FakeTenantMover::strict`], a copy needs the source `fenced` and the destination
//!   `importing` (409 otherwise). Without it, copies ignore residency, for tests whose
//!   residency lives in another fake.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::{Residency, ShardId};
use sha2::{Digest, Sha256};

use crate::error::AppError;
use crate::ports::tenant_mover::{
    CopiedRows, PurgeProgress, TableChecksum, TenantMover, purgeable,
};

/// The calls [`FakeTenantMover`] can be told to fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MoverOp {
    Copy,
    Checksum,
    AdvanceSequences,
    Purge,
}

type Rows = BTreeMap<(ShardId, TenantId, String), Vec<String>>;

/// A tenant's residency on one shard, with what migration 1121 records about it.
#[derive(Debug, Clone, Copy)]
struct Resident {
    state: Residency,
    served: bool,
    /// The fake time it last went `fenced` -> `departed`.
    left_at: Option<Duration>,
}

#[derive(Debug, Default)]
struct State {
    rows: Rows,
    residency: BTreeMap<(ShardId, TenantId), Resident>,
    /// Fake time, moved by [`FakeTenantMover::pass_time`].
    now: Duration,
    failing: BTreeSet<MoverOp>,
    calls: Vec<MoverOp>,
    advanced: Vec<(ShardId, ShardId)>,
}

impl State {
    fn residency(&self, shard: &ShardId, tenant: TenantId) -> Option<Residency> {
        self.residency
            .get(&(shard.clone(), tenant))
            .map(|r| r.state)
    }

    fn purgeable(&self, shard: &ShardId, tenant: TenantId, retention: Duration) -> bool {
        self.residency
            .get(&(shard.clone(), tenant))
            .is_some_and(|r| {
                let leaving = matches!(r.state, Residency::Importing | Residency::Departed);
                let ago = r.left_at.map(|at| self.now.saturating_sub(at));
                purgeable(leaving, r.served, ago, retention)
            })
    }

    fn has_rows(&self, shard: &ShardId, tenant: TenantId) -> bool {
        self.rows.keys().any(|(s, t, _)| s == shard && *t == tenant)
    }
}

#[derive(Debug)]
pub struct FakeTenantMover {
    tables: Vec<String>,
    /// A group's first table and the tables copied with it.
    groups: BTreeMap<String, Vec<String>>,
    retention: Duration,
    strict: bool,
    state: Mutex<State>,
}

impl FakeTenantMover {
    /// A mover whose manifest is `tables`, in copy order, with a 24-hour retention.
    pub fn new(tables: &[&str]) -> Self {
        Self {
            tables: tables.iter().map(|t| (*t).to_owned()).collect(),
            groups: BTreeMap::new(),
            retention: Duration::from_hours(24),
            strict: false,
            state: Mutex::default(),
        }
    }

    /// `members` are copied with `leader`, in one go.
    #[must_use]
    pub fn grouped(mut self, leader: &str, members: &[&str]) -> Self {
        let members = members.iter().map(|m| (*m).to_owned()).collect();
        self.groups.insert(leader.to_owned(), members);
        self
    }

    /// The source retention (`move.source_retention_hours`).
    #[must_use]
    pub fn with_retention(mut self, retention: Duration) -> Self {
        self.retention = retention;
        self
    }

    /// Copies check residency as the Postgres adapter does.
    #[must_use]
    pub fn strict(mut self) -> Self {
        self.strict = true;
        self
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Puts `rows` into `table` of `tenant` on `shard`, replacing what was there.
    pub fn seed(&self, shard: &ShardId, tenant: TenantId, table: &str, rows: &[&str]) {
        let rows = rows.iter().map(|r| (*r).to_owned()).collect();
        let key = (shard.clone(), tenant, table.to_owned());
        self.state().rows.insert(key, rows);
    }

    /// The rows of `table` of `tenant` on `shard`.
    pub fn rows(&self, shard: &ShardId, tenant: TenantId, table: &str) -> Vec<String> {
        let key = (shard.clone(), tenant, table.to_owned());
        self.state().rows.get(&key).cloned().unwrap_or_default()
    }

    /// The tenants holding rows on `shard`.
    pub fn tenants(&self, shard: &ShardId) -> BTreeSet<TenantId> {
        let state = self.state();
        let keys = state.rows.keys().filter(|(s, _, _)| s == shard);
        keys.map(|(_, tenant, _)| *tenant).collect()
    }

    /// Every table's rows of `tenant` on `shard`.
    pub fn tenant_rows(&self, shard: &ShardId, tenant: TenantId) -> BTreeMap<String, Vec<String>> {
        let state = self.state();
        let on_shard = state
            .rows
            .iter()
            .filter(|((s, t, _), _)| s == shard && *t == tenant);
        on_shard
            .map(|((_, _, table), rows)| (table.clone(), rows.clone()))
            .collect()
    }

    /// Sets `tenant`'s residency on `shard`, recording whether the shard served it and when it
    /// left, as migration 1121 does.
    pub fn set_residency(&self, shard: &ShardId, tenant: TenantId, to: Residency) {
        let mut state = self.state();
        let now = state.now;
        let key = (shard.clone(), tenant);
        let before = state.residency.get(&key).copied();
        let left =
            before.is_some_and(|r| r.state == Residency::Fenced) && to == Residency::Departed;
        let resident = Resident {
            state: to,
            served: before.is_some_and(|r| r.served)
                || matches!(to, Residency::Active | Residency::Fenced),
            left_at: if left {
                Some(now)
            } else {
                before.and_then(|r| r.left_at)
            },
        };
        state.residency.insert(key, resident);
    }

    /// `tenant`'s residency on `shard`.
    pub fn residency(&self, shard: &ShardId, tenant: TenantId) -> Option<Residency> {
        self.state().residency(shard, tenant)
    }

    /// Marks `tenant` departed on `shard`. A shard that never served it (an aborted import, or
    /// a test that did not set residency first) may purge it at once; one it left must wait
    /// for the retention.
    pub fn depart(&self, shard: &ShardId, tenant: TenantId) {
        self.set_residency(shard, tenant, Residency::Departed);
    }

    /// Moves the fake's clock on by `by`.
    pub fn pass_time(&self, by: Duration) {
        self.state().now += by;
    }

    /// The next call of `op` fails with 503 `shard_unavailable`.
    pub fn fail_next(&self, op: MoverOp) {
        self.state().failing.insert(op);
    }

    /// Every call made, in order.
    pub fn calls(&self) -> Vec<MoverOp> {
        self.state().calls.clone()
    }

    /// The `(from, to)` pairs whose sequences were advanced.
    pub fn advanced(&self) -> Vec<(ShardId, ShardId)> {
        self.state().advanced.clone()
    }

    /// Records the call; fails it when it was told to.
    fn enter(&self, op: MoverOp) -> Result<MutexGuard<'_, State>, AppError> {
        let mut state = self.state();
        state.calls.push(op);
        if state.failing.remove(&op) {
            return Err(AppError::shard_unavailable());
        }
        Ok(state)
    }

    fn known(&self, table: &str) -> Result<(), AppError> {
        if self.tables.iter().any(|t| t == table) {
            Ok(())
        } else {
            Err(AppError::invalid(format!("{table} is not in the manifest")))
        }
    }

    /// Whether `table` is copied with another table of its group.
    fn is_member(&self, table: &str) -> bool {
        self.groups.values().any(|m| m.iter().any(|t| t == table))
    }

    /// The tables a copy of `table` writes: it and its group.
    fn group(&self, table: &str) -> Vec<String> {
        let members = self.groups.get(table).cloned().unwrap_or_default();
        std::iter::once(table.to_owned()).chain(members).collect()
    }

    /// The tables a copy of `table` clears first: every table for the first, else its group.
    fn cleared(&self, table: &str) -> Vec<String> {
        if self.tables.first().is_some_and(|t| t == table) {
            self.tables.clone()
        } else {
            self.group(table)
        }
    }

    /// 409 `conflict` unless the source is `fenced` and the destination `importing`.
    fn check_sides(
        state: &State,
        (from, to): (&ShardId, &ShardId),
        tenant: TenantId,
    ) -> Result<(), AppError> {
        let source = state.residency(from, tenant);
        let destination = state.residency(to, tenant);
        if source == Some(Residency::Fenced) && destination == Some(Residency::Importing) {
            return Ok(());
        }
        Err(AppError::conflict(format!(
            "a copy needs the source fenced and the destination importing, not {source:?} and \
             {destination:?}"
        )))
    }
}

/// The digest of a set of rows: SHA-256 over the sorted rows, so order does not matter.
pub(crate) fn digest(rows: &[String]) -> String {
    let mut sorted: Vec<&String> = rows.iter().collect();
    sorted.sort();
    let mut hasher = Sha256::new();
    for row in sorted {
        hasher.update(row.as_bytes());
        hasher.update([0]);
    }
    hasher.finalize().iter().fold(String::new(), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    })
}

#[async_trait]
impl TenantMover for FakeTenantMover {
    fn tables(&self) -> Vec<String> {
        self.tables.clone()
    }

    async fn copy_table(
        &self,
        from: &ShardId,
        to: &ShardId,
        tenant: TenantId,
        table: &str,
    ) -> Result<CopiedRows, AppError> {
        self.known(table)?;
        let mut state = self.enter(MoverOp::Copy)?;
        let on = |shard: &ShardId, t: &str| (shard.clone(), tenant, t.to_owned());
        if self.is_member(table) {
            let rows = state.rows.get(&on(to, table)).map_or(0, Vec::len);
            return Ok(CopiedRows(rows as u64));
        }
        if self.strict {
            Self::check_sides(&state, (from, to), tenant)?;
        }
        for cleared in self.cleared(table) {
            state.rows.remove(&on(to, &cleared));
        }
        let mut first = None;
        for member in self.group(table) {
            let rows = state.rows.get(&on(from, &member)).cloned();
            first.get_or_insert(rows.as_ref().map_or(0, Vec::len));
            if let Some(rows) = rows.filter(|r| !r.is_empty()) {
                state.rows.insert(on(to, &member), rows);
            }
        }
        Ok(CopiedRows(first.unwrap_or_default() as u64))
    }

    async fn checksum(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        table: &str,
    ) -> Result<TableChecksum, AppError> {
        self.known(table)?;
        let state = self.enter(MoverOp::Checksum)?;
        let key = (shard.clone(), tenant, table.to_owned());
        let rows = state.rows.get(&key).cloned().unwrap_or_default();
        Ok(TableChecksum {
            table: table.to_owned(),
            rows: rows.len() as u64,
            digest: digest(&rows),
        })
    }

    async fn advance_sequences(&self, from: &ShardId, to: &ShardId) -> Result<(), AppError> {
        let mut state = self.enter(MoverOp::AdvanceSequences)?;
        state.advanced.push((from.clone(), to.clone()));
        Ok(())
    }

    async fn may_receive(&self, shard: &ShardId, tenant: TenantId) -> Result<bool, AppError> {
        let state = self.state();
        Ok(state.residency(shard, tenant).is_none()
            || state.purgeable(shard, tenant, self.retention))
    }

    async fn departed(&self, shard: &ShardId) -> Result<Vec<TenantId>, AppError> {
        let state = self.state();
        Ok(state
            .residency
            .iter()
            .filter(|((s, _), r)| s == shard && r.state == Residency::Departed)
            .map(|((_, t), _)| *t)
            .filter(|t| state.purgeable(shard, *t, self.retention) && state.has_rows(shard, *t))
            .collect())
    }

    async fn purge_departed(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        batch_rows: u32,
    ) -> Result<PurgeProgress, AppError> {
        let mut state = self.enter(MoverOp::Purge)?;
        if !state.purgeable(shard, tenant, self.retention) {
            return Err(AppError::conflict(
                "the tenant has not departed this shard, or left it within the retention",
            ));
        }
        let mut budget = usize::try_from(batch_rows).unwrap_or(usize::MAX);
        let mut deleted = 0;
        // Children first: the manifest's reverse order.
        for table in self.tables.iter().rev() {
            let key = (shard.clone(), tenant, table.clone());
            let Some(rows) = state.rows.get_mut(&key) else {
                continue;
            };
            let take = budget.min(rows.len());
            rows.truncate(rows.len() - take);
            (budget, deleted) = (budget - take, deleted + take);
            if rows.is_empty() {
                state.rows.remove(&key);
            }
        }
        Ok(PurgeProgress {
            deleted: deleted as u64,
            done: !state.has_rows(shard, tenant),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids() -> (ShardId, ShardId, TenantId) {
        let s = |id| ShardId::parse(id).unwrap();
        (
            s("s0"),
            s("s1"),
            TenantId::from_uuid(uuid::Uuid::from_u128(7)),
        )
    }

    #[tokio::test]
    async fn a_copy_is_idempotent_and_checksums_match() {
        let (s0, s1, tenant) = ids();
        let mover = FakeTenantMover::new(&["tenants", "nodes"]);
        mover.seed(&s0, tenant, "nodes", &["b", "a"]);
        for _ in 0..2 {
            let copied = mover.copy_table(&s0, &s1, tenant, "nodes").await.unwrap();
            assert_eq!(copied, CopiedRows(2));
        }
        let source = mover.checksum(&s0, tenant, "nodes").await.unwrap();
        let dest = mover.checksum(&s1, tenant, "nodes").await.unwrap();
        assert_eq!(source, dest);
        mover.seed(&s1, tenant, "nodes", &["a", "tampered"]);
        assert_ne!(mover.checksum(&s1, tenant, "nodes").await.unwrap(), source);
        let unknown = mover.copy_table(&s0, &s1, tenant, "secrets").await;
        assert_eq!(
            unknown.unwrap_err().code(),
            crate::ErrorCode::InvalidRequest
        );
    }

    #[tokio::test]
    async fn a_strict_copy_needs_residency_and_copies_groups_together() {
        let (s0, s1, tenant) = ids();
        let mover = FakeTenantMover::new(&["tenants", "drives", "nodes", "labels"])
            .grouped("drives", &["nodes"])
            .strict();
        mover.seed(&s0, tenant, "drives", &["d"]);
        mover.seed(&s0, tenant, "nodes", &["root", "file"]);
        mover.seed(&s1, tenant, "labels", &["stale"]);
        let refused = mover.copy_table(&s0, &s1, tenant, "drives").await;
        assert_eq!(refused.unwrap_err().code(), crate::ErrorCode::Conflict);

        mover.set_residency(&s0, tenant, Residency::Fenced);
        mover.set_residency(&s1, tenant, Residency::Importing);
        let drives = mover.copy_table(&s0, &s1, tenant, "drives").await.unwrap();
        assert_eq!(drives, CopiedRows(1));
        assert_eq!(mover.rows(&s1, tenant, "nodes").len(), 2, "with its group");
        assert_eq!(mover.rows(&s1, tenant, "labels"), ["stale"]);
        let nodes = mover.copy_table(&s0, &s1, tenant, "nodes").await.unwrap();
        assert_eq!(nodes, CopiedRows(2), "a member reports its rows");
        mover.copy_table(&s0, &s1, tenant, "tenants").await.unwrap();
        assert_eq!(
            mover.rows(&s1, tenant, "labels"),
            Vec::<String>::new(),
            "the first table clears every table"
        );
    }

    #[tokio::test]
    async fn purge_needs_departure_and_works_in_batches() {
        let (s0, _, tenant) = ids();
        let mover = FakeTenantMover::new(&["tenants", "nodes"]);
        mover.seed(&s0, tenant, "tenants", &["t"]);
        mover.seed(&s0, tenant, "nodes", &["a", "b"]);
        let refused = mover.purge_departed(&s0, tenant, 10).await.unwrap_err();
        assert_eq!(refused.code(), crate::ErrorCode::Conflict);
        mover.depart(&s0, tenant);
        let first = mover.purge_departed(&s0, tenant, 2).await.unwrap();
        assert_eq!(
            first,
            PurgeProgress {
                deleted: 2,
                done: false
            }
        );
        assert_eq!(mover.rows(&s0, tenant, "tenants"), ["t"], "children first");
        assert_eq!(mover.departed(&s0).await.unwrap(), [tenant]);
        let last = mover.purge_departed(&s0, tenant, 2).await.unwrap();
        assert_eq!(
            last,
            PurgeProgress {
                deleted: 1,
                done: true
            }
        );
        assert_eq!(
            mover.departed(&s0).await.unwrap(),
            Vec::<TenantId>::new(),
            "nothing left"
        );
    }

    #[tokio::test]
    async fn a_shard_that_served_the_tenant_keeps_it_for_the_retention() {
        let (s0, s1, tenant) = ids();
        let mover = FakeTenantMover::new(&["tenants"]).with_retention(Duration::from_hours(2));
        for shard in [&s0, &s1] {
            mover.seed(shard, tenant, "tenants", &["t"]);
        }
        mover.set_residency(&s0, tenant, Residency::Active);
        mover.set_residency(&s0, tenant, Residency::Fenced);
        mover.set_residency(&s0, tenant, Residency::Departed);
        mover.set_residency(&s1, tenant, Residency::Importing);

        // The destination never served the tenant: its partial copy may go at once.
        assert!(mover.purge_departed(&s1, tenant, 10).await.unwrap().done);
        // The source keeps it, even when it is importing again (a move back).
        mover.set_residency(&s0, tenant, Residency::Importing);
        let early = mover.purge_departed(&s0, tenant, 10).await;
        assert_eq!(early.unwrap_err().code(), crate::ErrorCode::Conflict);
        mover.set_residency(&s0, tenant, Residency::Departed);
        assert_eq!(mover.departed(&s0).await.unwrap(), Vec::<TenantId>::new());

        mover.pass_time(Duration::from_hours(2));
        assert_eq!(mover.departed(&s0).await.unwrap(), [tenant]);
        assert!(mover.purge_departed(&s0, tenant, 10).await.unwrap().done);
    }

    #[tokio::test]
    async fn an_injected_failure_fails_one_call() {
        let (s0, s1, _) = ids();
        let mover = FakeTenantMover::new(&[]);
        mover.fail_next(MoverOp::AdvanceSequences);
        let err = mover.advance_sequences(&s0, &s1).await.unwrap_err();
        assert_eq!(err.code(), crate::ErrorCode::ShardUnavailable);
        mover.advance_sequences(&s0, &s1).await.unwrap();
        assert_eq!(mover.advanced(), [(s0, s1)]);
        assert_eq!(mover.calls().len(), 2);
    }
}
