//! An in-memory mover: each shard is a map of `(tenant, table)` to row texts. Tests seed rows,
//! mark tenants departed, make the next call of an operation fail, and read what was called.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::ShardId;
use sha2::{Digest, Sha256};

use crate::error::AppError;
use crate::ports::tenant_mover::{CopiedRows, PurgeProgress, TableChecksum, TenantMover};

/// The calls [`FakeTenantMover`] can be told to fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MoverOp {
    Copy,
    Checksum,
    AdvanceSequences,
    Purge,
}

type Rows = BTreeMap<(ShardId, TenantId, String), Vec<String>>;

#[derive(Debug, Default)]
struct State {
    rows: Rows,
    departed: BTreeSet<(ShardId, TenantId)>,
    failing: BTreeSet<MoverOp>,
    calls: Vec<MoverOp>,
    advanced: Vec<(ShardId, ShardId)>,
}

#[derive(Debug)]
pub struct FakeTenantMover {
    tables: Vec<String>,
    state: Mutex<State>,
}

impl FakeTenantMover {
    /// A mover whose manifest is `tables`, in copy order.
    pub fn new(tables: &[&str]) -> Self {
        Self {
            tables: tables.iter().map(|t| (*t).to_owned()).collect(),
            state: Mutex::default(),
        }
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

    /// Marks `tenant` departed on `shard`, so its rows may be purged there.
    pub fn depart(&self, shard: &ShardId, tenant: TenantId) {
        self.state().departed.insert((shard.clone(), tenant));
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
}

/// The digest of a set of rows: SHA-256 over the sorted rows, so order does not matter.
fn digest(rows: &[String]) -> String {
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
        let source = (from.clone(), tenant, table.to_owned());
        let rows = state.rows.get(&source).cloned().unwrap_or_default();
        let copied = rows.len() as u64;
        state
            .rows
            .insert((to.clone(), tenant, table.to_owned()), rows);
        Ok(CopiedRows(copied))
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

    async fn departed(&self, shard: &ShardId) -> Result<Vec<TenantId>, AppError> {
        let state = self.state();
        let has_rows =
            |tenant: &TenantId| state.rows.keys().any(|(s, t, _)| s == shard && t == tenant);
        Ok(state
            .departed
            .iter()
            .filter(|(s, t)| s == shard && has_rows(t))
            .map(|(_, t)| *t)
            .collect())
    }

    async fn purge_departed(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        batch_rows: u32,
    ) -> Result<PurgeProgress, AppError> {
        let mut state = self.enter(MoverOp::Purge)?;
        if !state.departed.contains(&(shard.clone(), tenant)) {
            return Err(AppError::conflict("the tenant has not departed this shard"));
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
        let done = !state
            .rows
            .keys()
            .any(|(s, t, _)| s == shard && *t == tenant);
        Ok(PurgeProgress {
            deleted: deleted as u64,
            done,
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
