//! The outbox relay (`rebac.outbox_relay`, design D-2.4): a singleton that delivers what the
//! request path did not, oldest first.
//!
//! It takes entries the request path left behind (a crash after the commit, a delivery that
//! failed and went back to pending, an entry queued behind an older change to the same object,
//! the backfill's entries) once they are older than the request path's delivery window and past
//! their retry time, or their lease expired. A claimed list is delivered in ID order.
//!
//! - **Unknown outcome** (`Unavailable`): the entry goes back to pending with an exponential
//!   backoff ([`super::delivery::retry_after`]); later entries that change one of its objects
//!   are released untouched, so they keep their order, and the pass ends (the graph is
//!   probably down).
//! - **Rejected**: sending the batch again cannot help, so the entry is marked `failed` and no
//!   longer holds back later changes to its objects. The tick then reports how many entries
//!   failed (a warning in the worker's log); docs/authz.md says what an operator does next.
//!
//! After each round the relay appends one hidden `relationships.delivered` event per tenant it
//! delivered to and wakes the event bus, so other nodes drop the decisions they cached before
//! the late delivery (decision B7).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{EventKind, NewEvent, ObjectRef, TenantId};

use super::delivery::{DeliveryTiming, Finish};
use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::{EventBus, OutboxClaim, RebacError, RebacPort};
use crate::uow::UnitOfWork;

/// Delivers pending outbox entries.
#[derive(Debug)]
pub struct OutboxRelay {
    graph: Arc<dyn RebacPort>,
    uow: Arc<dyn UnitOfWork>,
    timing: DeliveryTiming,
    batch: u32,
    bus: Option<Arc<dyn EventBus>>,
}

/// What became of the claimed entries of one round.
#[derive(Debug, Default)]
struct Pass {
    /// Objects of entries left pending: later changes to them wait.
    blocked: BTreeSet<ObjectRef>,
    /// The graph is unreachable: release the rest.
    unreachable: Option<AppError>,
    /// Another node took the singleton: release the rest.
    lock_lost: bool,
    /// Entries delivered, per tenant.
    delivered: BTreeMap<TenantId, usize>,
    /// Entries the graph rejected, now failed.
    failed: usize,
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
            bus: None,
        }
    }

    /// Claims `batch` entries per round (tests use small batches).
    #[must_use]
    pub fn with_batch(mut self, batch: u32) -> Self {
        self.batch = batch.max(1);
        self
    }

    /// Wakes the other nodes through `bus` after each round that delivered something.
    #[must_use]
    pub fn with_bus(mut self, bus: Arc<dyn EventBus>) -> Self {
        self.bus = Some(bus);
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

    /// Delivers one claimed entry, unless an earlier failure in this round blocks it.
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
        match &written {
            Ok(()) => *pass.delivered.entry(claim.entry.tenant).or_default() += 1,
            Err(RebacError::Rejected(_)) => pass.failed += 1,
            Err(err @ RebacError::Unavailable(_)) => {
                pass.blocked.extend(objects);
                pass.unreachable = Some(AppError::from(err.clone()));
            }
        }
        let how = written
            .as_ref()
            .err()
            .map_or(Finish::Delivered, Finish::Failed);
        self.finish(claim, how).await
    }

    /// Delivers one claimed list and announces what reached the graph.
    async fn round(
        &self,
        claims: &[OutboxClaim],
        guard: &mut dyn SingletonGuard,
    ) -> Result<Pass, AppError> {
        let mut pass = Pass::default();
        for claim in claims {
            if !pass.halted() && !guard.still_held().await {
                pass.lock_lost = true;
            }
            self.deliver(claim, &mut pass).await?;
        }
        self.announce(&pass.delivered).await?;
        Ok(pass)
    }

    /// One hidden `relationships.delivered` event per tenant, then a wake-up.
    async fn announce(&self, delivered: &BTreeMap<TenantId, usize>) -> Result<(), AppError> {
        if delivered.is_empty() {
            return Ok(());
        }
        let mut tx = self.uow.begin().await?;
        let mut last = None;
        for (tenant, entries) in delivered {
            let event = NewEvent::new(*tenant, EventKind::RelationshipsDelivered, None)
                .field("entries", *entries);
            last = Some(tx.events().append(&event).await?);
        }
        tx.commit().await?;
        // A lost wake-up only leaves other nodes' caches to their TTL.
        if let (Some(bus), Some(seq)) = (&self.bus, last) {
            let _ = bus.publish(seq).await;
        }
        Ok(())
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
        let mut failed = 0;
        loop {
            let claims = self.claim().await?;
            let pass = self.round(&claims, guard).await?;
            failed += pass.failed;
            if let Some(err) = pass.unreachable {
                return Err(err);
            }
            // A short round was the last; a round that delivered nothing cannot repeat forever.
            let full = claims.len() >= usize::try_from(self.batch).unwrap_or(usize::MAX);
            if pass.lock_lost || !full || pass.delivered.is_empty() {
                break;
            }
        }
        if failed > 0 {
            return Err(AppError::internal(format!(
                "the graph rejected {failed} relationship batches; they are marked failed in \
                 relationship_outbox"
            )));
        }
        Ok(())
    }
}
