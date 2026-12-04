//! The outbox relay (`rebac.outbox_relay`, design D-2.4): a singleton that delivers what the
//! request path did not, oldest first.
//!
//! It takes entries the request path left behind (a crash after the commit, a delivery that
//! failed and went back to pending, an entry queued behind an older change to the same object,
//! the backfill's entries) once they are older than the request path's delivery window or
//! their lease expired. A claimed list is delivered in ID order. When a write fails, later
//! entries that change one of the failed entry's objects are released untouched, so they keep
//! their order; an unreachable graph ends the pass, and the next pass retries.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::ObjectRef;

use super::delivery::{DeliveryTiming, Finish};
use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::{OutboxClaim, RebacError, RebacPort};
use crate::uow::UnitOfWork;

/// Delivers pending outbox entries.
#[derive(Debug)]
pub struct OutboxRelay {
    graph: Arc<dyn RebacPort>,
    uow: Arc<dyn UnitOfWork>,
    timing: DeliveryTiming,
    batch: u32,
}

/// What became of the claimed entries of one pass.
#[derive(Debug, Default)]
struct Pass {
    /// Objects of failed or skipped entries: later changes to them wait.
    blocked: BTreeSet<ObjectRef>,
    /// The graph is unreachable: release the rest.
    unreachable: Option<AppError>,
    /// Another node took the singleton: release the rest.
    lock_lost: bool,
    delivered: usize,
}

impl Pass {
    fn halted(&self) -> bool {
        self.lock_lost || self.unreachable.is_some()
    }
}

impl OutboxRelay {
    /// The singleton's lock name.
    pub const NAME: &'static str = "rebac.outbox_relay";
    /// Pause between two passes.
    pub const INTERVAL: Duration = Duration::from_secs(1);
    /// Entries claimed per round.
    pub const BATCH: u32 = 100;

    pub fn new(
        graph: Arc<dyn RebacPort>,
        uow: Arc<dyn UnitOfWork>,
        timing: DeliveryTiming,
    ) -> Self {
        Self {
            graph,
            uow,
            timing,
            batch: Self::BATCH,
        }
    }

    /// Claims `batch` entries per round (tests use small batches).
    #[must_use]
    pub fn with_batch(mut self, batch: u32) -> Self {
        self.batch = batch.max(1);
        self
    }

    async fn claim(&self) -> Result<Vec<OutboxClaim>, AppError> {
        let mut tx = self.uow.begin().await?;
        let claims = tx
            .outbox()
            .claim_pending(self.timing.write_timeout, self.timing.lease, self.batch)
            .await?;
        tx.commit().await?;
        Ok(claims)
    }

    async fn finish(&self, claim: &OutboxClaim, how: Finish<'_>) -> Result<(), AppError> {
        let mut tx = self.uow.begin().await?;
        how.apply(tx.as_mut(), claim).await?;
        tx.commit().await
    }

    /// Delivers one claimed entry, unless an earlier failure in this pass blocks it.
    async fn deliver(&self, claim: &OutboxClaim, pass: &mut Pass) -> Result<(), AppError> {
        let objects = claim.entry.batch.objects();
        if pass.halted() || !pass.blocked.is_disjoint(&objects) {
            pass.blocked.extend(objects);
            return self.finish(claim, Finish::Released).await;
        }
        let written = tokio::time::timeout(
            self.timing.write_timeout,
            self.graph.write(&claim.entry.batch),
        )
        .await
        .unwrap_or_else(|_| {
            Err(RebacError::Unavailable(
                "the relationship write timed out".into(),
            ))
        });
        match written {
            Ok(()) => {
                pass.delivered += 1;
                self.finish(claim, Finish::Delivered).await
            }
            Err(err) => {
                pass.blocked.extend(objects);
                if matches!(err, RebacError::Unavailable(_)) {
                    pass.unreachable = Some(AppError::from(err.clone()));
                }
                self.finish(claim, Finish::Failed(&err.to_string())).await
            }
        }
    }
}

#[async_trait]
impl SingletonTask for OutboxRelay {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        Self::INTERVAL
    }

    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        loop {
            let claims = self.claim().await?;
            let mut pass = Pass::default();
            for claim in &claims {
                if !pass.halted() && !guard.still_held().await {
                    pass.lock_lost = true;
                }
                self.deliver(claim, &mut pass).await?;
            }
            if let Some(err) = pass.unreachable {
                return Err(err);
            }
            // A short round was the last; a round of only failures cannot repeat forever.
            let full = claims.len() >= usize::try_from(self.batch).unwrap_or(usize::MAX);
            if pass.lock_lost || !full || pass.delivered == 0 {
                return Ok(());
            }
        }
    }
}
