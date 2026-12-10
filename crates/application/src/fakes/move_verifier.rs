//! An in-memory verifier over a [`FakeTenantMover`]'s rows: a row's key is its text up to the
//! first comma (`{"key": "<that text>"}`), so `"1,a"` and `"1,b"` are two versions of row 1.
//! A key ending in `-<number>` also carries that number as its `seq` (`"events-2"` is
//! `{"key": "events-2", "seq": 2}`), as an event's key does.
//! Chunks and row digests use the fake mover's digest, so a chunk spanning a whole table
//! matches [`TenantMover::checksum`](crate::ports::tenant_mover::TenantMover::checksum) there.
//!
//! Tests set the WAL position the source reports, script the events that are not `moved_in`, drop a table on a shard, drop the held
//! snapshots (a mover that stopped) and make the next call of an operation fail. An exported
//! snapshot is a copy of the shard's rows of every tenant the mover holds there at export
//! time; `hold_for` is not enforced (the application bounds pass 3 on its own clock).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::ShardId;
use serde_json::{Value, json};

use super::tenant_mover::{FakeTenantMover, digest};
use crate::error::AppError;
use crate::ports::move_verifier::{Chunk, KeyRange, MoveVerifier, key_text};
use crate::ports::tenant_mover::{TableChecksum, TenantMover};
use crate::ports::tenant_moves::MoveId;
use crate::ports::tenant_replicator::Lsn;

/// The calls [`FakeMoveVerifier`] can be told to fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum VerifierOp {
    Chunk,
    RowDigests,
    NotMovedIn,
    ExportSnapshot,
    SnapshotChecksum,
}

/// The rows of one snapshot: `(tenant, table)` to rows.
type Frozen = BTreeMap<(TenantId, String), Vec<String>>;

#[derive(Debug, Default)]
struct State {
    /// Events not `moved_in`, by shard and tenant.
    not_moved_in: BTreeMap<(ShardId, TenantId), Vec<i64>>,
    snapshots: BTreeMap<MoveId, (ShardId, String, Frozen)>,
    /// What [`MoveVerifier::current_lsn`] answers.
    position: Lsn,
    /// Tables missing on a shard (a schema that drifted).
    missing: BTreeSet<(ShardId, String)>,
    exported: u32,
    failing: BTreeSet<VerifierOp>,
    calls: Vec<VerifierOp>,
}

/// See the module documentation.
#[derive(Debug)]
pub struct FakeMoveVerifier {
    mover: Arc<FakeTenantMover>,
    state: Mutex<State>,
}

/// The key of a fake row: its text up to the first comma, with the number after its last `-`
/// as `seq`.
pub fn row_key(row: &str) -> Value {
    let key = key_of(row);
    let seq = key
        .rsplit_once('-')
        .and_then(|(_, n)| n.parse::<i64>().ok());
    match seq {
        Some(seq) => json!({ "key": key, "seq": seq }),
        None => json!({ "key": key }),
    }
}

fn key_of(row: &str) -> String {
    row.split(',').next().unwrap_or_default().to_owned()
}

/// The key text of a range bound (`{"key": ...}`).
fn bound(key: Option<&Value>) -> Option<String> {
    key.and_then(|k| k.get("key"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

impl FakeMoveVerifier {
    pub fn new(mover: Arc<FakeTenantMover>) -> Self {
        Self {
            mover,
            state: Mutex::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `tenant`'s events numbered `seqs` on `shard` are not `moved_in`.
    pub fn set_not_moved_in(&self, shard: &ShardId, tenant: TenantId, seqs: &[i64]) {
        let key = (shard.clone(), tenant);
        self.state().not_moved_in.insert(key, seqs.to_vec());
    }

    /// [`MoveVerifier::current_lsn`] answers `position` (0 until set).
    pub fn set_position(&self, position: Lsn) {
        self.state().position = position;
    }

    /// `table` does not exist on `shard`: reading it fails as PostgreSQL does.
    pub fn drop_table(&self, shard: &ShardId, table: &str) {
        self.state()
            .missing
            .insert((shard.clone(), table.to_owned()));
    }

    /// Forgets every held snapshot, as a process that stopped does.
    pub fn drop_snapshots(&self) {
        self.state().snapshots.clear();
    }

    /// The moves whose snapshot is held.
    pub fn held(&self) -> Vec<MoveId> {
        self.state().snapshots.keys().copied().collect()
    }

    /// The next call of `op` fails with 503 `shard_unavailable`.
    pub fn fail_next(&self, op: VerifierOp) {
        self.state().failing.insert(op);
    }

    /// Every call made, in order.
    pub fn calls(&self) -> Vec<VerifierOp> {
        self.state().calls.clone()
    }

    fn enter(&self, op: VerifierOp) -> Result<MutexGuard<'_, State>, AppError> {
        let mut state = self.state();
        state.calls.push(op);
        if state.failing.remove(&op) {
            return Err(AppError::shard_unavailable());
        }
        Ok(state)
    }

    fn known(&self, table: &str) -> Result<(), AppError> {
        if self.mover.tables().iter().any(|t| t == table) {
            Ok(())
        } else {
            Err(AppError::invalid(format!("{table} is not in the manifest")))
        }
    }

    /// The rows of `table` of `tenant` on `shard`, sorted by key.
    fn sorted(&self, shard: &ShardId, tenant: TenantId, table: &str) -> Vec<String> {
        let mut rows = self.mover.rows(shard, tenant, table);
        rows.sort_by_key(|row| key_of(row));
        rows
    }
}

#[async_trait]
impl MoveVerifier for FakeMoveVerifier {
    async fn current_lsn(&self, _shard: &ShardId) -> Result<Lsn, AppError> {
        Ok(self.state().position)
    }

    async fn chunk(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        table: &str,
        range: &KeyRange,
        limit: Option<u32>,
    ) -> Result<Chunk, AppError> {
        self.known(table)?;
        let state = self.enter(VerifierOp::Chunk)?;
        if state.missing.contains(&(shard.clone(), table.to_owned())) {
            return Err(AppError::internal(format!(
                "{shard}: relation \"{table}\" does not exist"
            )));
        }
        drop(state);
        let (after, through) = (bound(range.after.as_ref()), bound(range.through.as_ref()));
        let limit = limit.map_or(usize::MAX, |n| n as usize);
        let rows: Vec<String> = self
            .sorted(shard, tenant, table)
            .into_iter()
            .filter(|row| after.as_ref().is_none_or(|a| key_of(row) > *a))
            .filter(|row| through.as_ref().is_none_or(|t| key_of(row) <= *t))
            .take(limit)
            .collect();
        Ok(Chunk {
            rows: rows.len() as u64,
            digest: digest(&rows),
            last: rows.last().map(|row| row_key(row)),
        })
    }

    async fn row_digests(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        table: &str,
        keys: &[Value],
    ) -> Result<BTreeMap<String, String>, AppError> {
        self.known(table)?;
        drop(self.enter(VerifierOp::RowDigests)?);
        let wanted: BTreeSet<String> = keys.iter().map(key_text).collect();
        Ok(self
            .sorted(shard, tenant, table)
            .into_iter()
            .map(|row| (key_text(&row_key(&row)), digest(&[row])))
            .filter(|(key, _)| wanted.contains(key))
            .collect())
    }

    async fn not_moved_in(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        after: Option<i64>,
        through: Option<i64>,
    ) -> Result<u64, AppError> {
        let state = self.enter(VerifierOp::NotMovedIn)?;
        let seqs = state.not_moved_in.get(&(shard.clone(), tenant));
        let within =
            |seq: &&i64| after.is_none_or(|a| **seq > a) && through.is_none_or(|t| **seq <= t);
        Ok(seqs.map_or(0, |s| s.iter().filter(within).count() as u64))
    }

    async fn export_snapshot(
        &self,
        shard: &ShardId,
        id: MoveId,
        _hold_for: Duration,
    ) -> Result<String, AppError> {
        let mut state = self.enter(VerifierOp::ExportSnapshot)?;
        state.exported += 1;
        let name = format!("fake-snapshot-{}", state.exported);
        drop(state);
        let mut frozen = Frozen::new();
        for tenant in self.mover.tenants(shard) {
            for (table, rows) in self.mover.tenant_rows(shard, tenant) {
                frozen.insert((tenant, table), rows);
            }
        }
        let held = (shard.clone(), name.clone(), frozen);
        self.state().snapshots.insert(id, held);
        Ok(name)
    }

    async fn snapshot_checksum(
        &self,
        shard: &ShardId,
        id: MoveId,
        tenant: TenantId,
        table: &str,
    ) -> Result<Option<TableChecksum>, AppError> {
        self.known(table)?;
        let state = self.enter(VerifierOp::SnapshotChecksum)?;
        let Some((on, _, frozen)) = state.snapshots.get(&id) else {
            return Ok(None);
        };
        if on != shard {
            return Ok(None);
        }
        let rows = frozen
            .get(&(tenant, table.to_owned()))
            .cloned()
            .unwrap_or_default();
        Ok(Some(TableChecksum {
            table: table.to_owned(),
            rows: rows.len() as u64,
            digest: digest(&rows),
        }))
    }

    async fn release_snapshot(&self, id: MoveId) {
        self.state().snapshots.remove(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (Arc<FakeTenantMover>, FakeMoveVerifier, ShardId, TenantId) {
        let mover = Arc::new(FakeTenantMover::new(&["nodes", "events"]));
        let verifier = FakeMoveVerifier::new(mover.clone());
        let tenant = TenantId::from_uuid(uuid::Uuid::from_u128(7));
        (mover, verifier, ShardId::single(), tenant)
    }

    #[tokio::test]
    async fn chunks_follow_key_order_and_a_whole_table_matches_the_checksum() {
        let (mover, verifier, s0, t) = setup();
        mover.seed(&s0, t, "nodes", &["3,c", "1,a", "2,b"]);
        let first = verifier
            .chunk(&s0, t, "nodes", &KeyRange::default(), Some(2))
            .await
            .unwrap();
        assert_eq!(first.rows, 2);
        assert_eq!(first.last, Some(row_key("2")));
        let rest = KeyRange {
            after: first.last.clone(),
            through: None,
        };
        let second = verifier
            .chunk(&s0, t, "nodes", &rest, Some(2))
            .await
            .unwrap();
        assert_eq!((second.rows, second.last), (1, Some(row_key("3"))));
        let whole = verifier
            .chunk(&s0, t, "nodes", &KeyRange::default(), None)
            .await
            .unwrap();
        let checksum = mover.checksum(&s0, t, "nodes").await.unwrap();
        assert_eq!((whole.rows, whole.digest), (checksum.rows, checksum.digest));
        let all = KeyRange::default();
        let unknown = verifier.chunk(&s0, t, "x", &all, None);
        assert_eq!(
            unknown.await.unwrap_err().code(),
            crate::ErrorCode::InvalidRequest
        );
    }

    #[tokio::test]
    async fn row_digests_list_only_existing_rows() {
        let (mover, verifier, s0, t) = setup();
        mover.seed(&s0, t, "nodes", &["1,a", "2,b"]);
        let keys = [row_key("1"), row_key("9")];
        let digests = verifier.row_digests(&s0, t, "nodes", &keys).await.unwrap();
        assert_eq!(digests.len(), 1);
        assert!(digests.contains_key(&key_text(&row_key("1"))));
    }

    #[tokio::test]
    async fn snapshots_freeze_the_rows_until_dropped() {
        let (mover, verifier, s0, t) = setup();
        mover.seed(&s0, t, "nodes", &["1,a"]);
        let id = MoveId(uuid::Uuid::from_u128(1));
        let hold = Duration::from_secs(60);
        verifier.export_snapshot(&s0, id, hold).await.unwrap();
        mover.seed(&s0, t, "nodes", &["1,a", "2,b"]);
        let frozen = verifier
            .snapshot_checksum(&s0, id, t, "nodes")
            .await
            .unwrap();
        assert_eq!(frozen.unwrap().rows, 1);
        verifier.drop_snapshots();
        let gone = verifier
            .snapshot_checksum(&s0, id, t, "nodes")
            .await
            .unwrap();
        assert_eq!(gone, None);
    }

    #[tokio::test]
    async fn events_not_moved_in_are_counted_within_the_range() {
        let (_, verifier, s0, t) = setup();
        verifier.set_not_moved_in(&s0, t, &[3, 8]);
        assert_eq!(verifier.not_moved_in(&s0, t, None, None).await.unwrap(), 2);
        assert_eq!(
            verifier.not_moved_in(&s0, t, Some(3), None).await.unwrap(),
            1
        );
        assert_eq!(
            verifier.not_moved_in(&s0, t, None, Some(5)).await.unwrap(),
            1
        );
    }
}
