//! `tenants.departed_purge`: deletes a departed tenant's rows after the retention (phase 8,
//! decision T18).
//!
//! A per-shard singleton: each shard's worker runtime registers one, bound to its shard, and
//! the lock is the shard's own (advisory locks are per database), so every shard elects its
//! own holder. Each tick asks the mover for the tenants that left this shard longer than
//! `move.source_retention_hours` ago and still have rows here, and purges each in batches of
//! `move.copy_batch_rows`, one transaction per batch, until nothing is left. It checks the lock
//! between batches and stops at once when it is lost; the next holder resumes where the rows
//! end, because a purge only ever deletes.
//!
//! With the catalog's moves ([`DepartedPurge::holding_sources`], every worker), a tenant whose
//! last move left this shard and holds its rows here after verification pass 3 found a
//! mismatch (phase 9, L15) is skipped until an operator releases them.
//!
//! Only rows are deleted, never an object of the blob store: the moved tenant's objects are in
//! use by the shard it lives on now (T19), so this task holds no blob store at all.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::ShardId;

use crate::error::{AppError, ErrorCode};
use crate::jobs::SingletonTask;
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::tenant_mover::TenantMover;
use crate::ports::tenant_moves::MoveStore;
use crate::tenancy::moves::source_held;

/// Pause between two ticks (T18: hourly).
const INTERVAL: Duration = Duration::from_hours(1);

/// The `tenants.departed_purge` singleton of one shard.
pub struct DepartedPurge {
    mover: Arc<dyn TenantMover>,
    shard: ShardId,
    batch_rows: u32,
    /// The catalog's moves, to skip a tenant whose rows a move holds here.
    moves: Option<Arc<dyn MoveStore>>,
}

impl fmt::Debug for DepartedPurge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DepartedPurge")
            .field("shard", &self.shard)
            .field("batch_rows", &self.batch_rows)
            .finish_non_exhaustive()
    }
}

impl DepartedPurge {
    pub const NAME: &'static str = "tenants.departed_purge";

    /// Purges departed tenants from `shard`, `batch_rows` (`move.copy_batch_rows`) rows per
    /// transaction; the mover applies the retention.
    pub fn new(mover: Arc<dyn TenantMover>, shard: ShardId, batch_rows: u32) -> Self {
        Self {
            mover,
            shard,
            batch_rows: batch_rows.max(1),
            moves: None,
        }
    }

    /// Skips the tenants whose last move holds its source rows on this shard (phase 9, L15),
    /// as `moves` records them.
    #[must_use]
    pub fn holding_sources(mut self, moves: Arc<dyn MoveStore>) -> Self {
        self.moves = Some(moves);
        self
    }

    /// The tenant's last move left this shard and holds its rows here.
    async fn held(&self, tenant: TenantId) -> Result<bool, AppError> {
        let Some(moves) = &self.moves else {
            return Ok(false);
        };
        let last = moves.latest(tenant).await?;
        Ok(last.is_some_and(|m| m.from == self.shard && source_held(&m)))
    }

    /// Purges `tenant` until nothing of it is left; `false` when the lock was lost first.
    async fn purge(
        &self,
        tenant: TenantId,
        guard: &mut dyn SingletonGuard,
    ) -> Result<bool, AppError> {
        loop {
            let progress = self
                .mover
                .purge_departed(&self.shard, tenant, self.batch_rows)
                .await?;
            if progress.done {
                tracing::info!(shard = %self.shard, %tenant, "departed tenant purged");
                return Ok(true);
            }
            if !guard.still_held().await {
                return Ok(false);
            }
        }
    }
}

#[async_trait]
impl SingletonTask for DepartedPurge {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        INTERVAL
    }

    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        for tenant in self.mover.departed(&self.shard).await? {
            if self.held(tenant).await? {
                tracing::warn!(shard = %self.shard, %tenant, "departed purge skipped: a move holds the tenant's rows after a failed verification");
                continue;
            }
            match self.purge(tenant, guard).await {
                Ok(true) => {}
                Ok(false) => return Ok(()),
                // Its residency changed since the list was read (a move back): not ours now.
                Err(err) if err.code() == ErrorCode::Conflict => {
                    tracing::warn!(shard = %self.shard, %tenant, "departed purge skipped: {err}");
                }
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::TenantId;
    use uuid::Uuid;

    use super::*;
    use crate::fakes::FakeSingletonLock;
    use crate::fakes::tenant_mover::{FakeTenantMover, MoverOp};
    use crate::ports::SingletonLock;

    fn shard(id: &str) -> ShardId {
        ShardId::parse(id).unwrap()
    }

    fn tenant(n: u128) -> TenantId {
        TenantId::from_uuid(Uuid::from_u128(n))
    }

    fn mover_with_rows() -> Arc<FakeTenantMover> {
        let mover = Arc::new(FakeTenantMover::new(&["tenants", "nodes"]));
        for (s, t) in [("s0", 1), ("s0", 2), ("s1", 3)] {
            mover.seed(&shard(s), tenant(t), "tenants", &["t"]);
            mover.seed(&shard(s), tenant(t), "nodes", &["a", "b", "c"]);
        }
        mover
    }

    /// A guard whose lock is lost after `checks` checks.
    #[derive(Debug)]
    struct Losing(u32);

    #[async_trait]
    impl SingletonGuard for Losing {
        async fn still_held(&mut self) -> bool {
            self.0 = self.0.saturating_sub(1);
            self.0 > 0
        }

        async fn release(self: Box<Self>) -> Result<(), AppError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn only_departed_tenants_of_its_shard_are_purged_in_batches() {
        let mover = mover_with_rows();
        mover.depart(&shard("s0"), tenant(1));
        mover.depart(&shard("s1"), tenant(3));
        let task = DepartedPurge::new(mover.clone(), shard("s0"), 2);
        let lock = FakeSingletonLock::default();
        let mut guard = lock.try_acquire(task.name()).await.unwrap().unwrap();

        task.tick(guard.as_mut()).await.unwrap();

        assert_eq!(
            mover.rows(&shard("s0"), tenant(1), "nodes"),
            Vec::<String>::new()
        );
        assert_eq!(
            mover.rows(&shard("s0"), tenant(1), "tenants"),
            Vec::<String>::new()
        );
        assert_eq!(
            mover.rows(&shard("s0"), tenant(2), "nodes").len(),
            3,
            "active"
        );
        assert_eq!(
            mover.rows(&shard("s1"), tenant(3), "nodes").len(),
            3,
            "other shard"
        );
        let purges = mover
            .calls()
            .iter()
            .filter(|c| **c == MoverOp::Purge)
            .count();
        assert_eq!(purges, 2, "four rows, two per batch");
        assert_eq!(task.name(), "tenants.departed_purge");
        assert_eq!(task.interval(), Duration::from_hours(1));
    }

    #[tokio::test]
    async fn a_lost_lock_stops_between_batches_and_the_next_holder_finishes() {
        let mover = mover_with_rows();
        mover.depart(&shard("s0"), tenant(1));
        let task = DepartedPurge::new(mover.clone(), shard("s0"), 1);

        task.tick(&mut Losing(1)).await.unwrap();
        assert_eq!(
            mover.rows(&shard("s0"), tenant(1), "nodes").len(),
            2,
            "one batch"
        );

        let lock = FakeSingletonLock::default();
        let mut guard = lock.try_acquire(task.name()).await.unwrap().unwrap();
        task.tick(guard.as_mut()).await.unwrap();
        assert_eq!(
            mover.departed(&shard("s0")).await.unwrap(),
            Vec::<TenantId>::new()
        );
    }

    #[tokio::test]
    async fn an_unavailable_shard_fails_the_tick() {
        let mover = mover_with_rows();
        mover.depart(&shard("s0"), tenant(1));
        mover.fail_next(MoverOp::Purge);
        let task = DepartedPurge::new(mover.clone(), shard("s0"), 10);
        let lock = FakeSingletonLock::default();
        let mut guard = lock.try_acquire(task.name()).await.unwrap().unwrap();
        let err = task.tick(guard.as_mut()).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::ShardUnavailable);
        task.tick(guard.as_mut()).await.unwrap();
        assert_eq!(
            mover.rows(&shard("s0"), tenant(1), "nodes"),
            Vec::<String>::new()
        );
    }
}
