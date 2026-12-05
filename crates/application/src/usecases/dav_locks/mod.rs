//! WebDAV locks across nodes (task 3.4, design D-4a.3, decision C14 of D-4a.6).
//!
//! Lock, refresh, unlock and discovery are filled by W2-DAV-LOCKS; every write use case
//! already honors locks through [`super::locks::ensure_writable`]. [`LockSweep`] deletes expired
//! rows (phase 7's garbage collection does not exist yet); expired rows are ignored when read,
//! so the sweep only bounds the table.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::Clock;
use crate::ports::singleton_lock::SingletonGuard;
use crate::uow::UnitOfWork;

/// Locks deleted per batch.
const BATCH: u32 = 500;
/// Pause between two passes.
const INTERVAL: Duration = Duration::from_mins(5);

/// The `dav.lock_sweep` singleton: deletes expired WebDAV locks in every tenant.
#[derive(Debug)]
pub struct LockSweep {
    uow: Arc<dyn UnitOfWork>,
    clock: Arc<dyn Clock>,
}

impl LockSweep {
    pub const NAME: &'static str = "dav.lock_sweep";

    pub fn new(uow: Arc<dyn UnitOfWork>, clock: Arc<dyn Clock>) -> Self {
        Self { uow, clock }
    }
}

#[async_trait]
impl SingletonTask for LockSweep {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        INTERVAL
    }

    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        loop {
            let mut tx = self.uow.begin().await?;
            let deleted = tx
                .dav_locks()
                .delete_expired(self.clock.now(), BATCH)
                .await?;
            tx.commit().await?;
            if deleted < u64::from(BATCH) || !guard.still_held().await {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{DavLock, LockDepth, LockScope, LockToken, SubjectId};
    use time::Duration as Span;

    use super::*;
    use crate::fakes::{FakeSingletonLock, FakeWorld};
    use crate::ports::{IdGen, SingletonLock};

    #[tokio::test]
    async fn the_sweep_deletes_only_expired_locks() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let mut tx = world.uow.begin().await.unwrap();
        for ttl in [-1, 60] {
            let lock = DavLock {
                tenant: world.tenant(),
                token: LockToken::new(world.ids.next()),
                node: root.id,
                owner: SubjectId::new("alice"),
                owner_info: None,
                scope: LockScope::Shared,
                depth: LockDepth::Zero,
                expires_at: world.clock.now() + Span::seconds(ttl),
            };
            tx.dav_locks().insert(&lock).await.unwrap();
        }
        tx.commit().await.unwrap();
        let sweep = LockSweep::new(world.uow.clone(), world.clock.clone());
        let lock = FakeSingletonLock::default();
        let mut guard = lock.try_acquire(sweep.name()).await.unwrap().unwrap();
        sweep.tick(guard.as_mut()).await.unwrap();
        let left = world.uow.state().await.dav_locks.locks;
        assert_eq!(left.len(), 1);
        assert!(left.values().all(|l| !l.is_expired(world.clock.now())));
    }
}
