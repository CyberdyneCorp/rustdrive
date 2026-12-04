//! Delivery on the request path and compensation (design D-2.4).
//!
//! A use case enqueues its relationship batches with [`super::enqueue`] inside its unit of
//! work, commits, then calls [`Relationships::deliver`] with a [`Compensation`] that knows how
//! to undo its domain change. Each entry is claimed, written to the graph within
//! `authz.pyloros.write_timeout_ms` and marked delivered. When a write fails:
//!
//! - [`GraphUndo::Revert`]: one compensating transaction undoes the domain rows, cancels the
//!   entries not delivered yet and enqueues the inverse of every entry that reached (or may
//!   have reached) the graph: the delivered ones, and the failed one when its outcome is
//!   unknown (`Unavailable`: a timeout or a 5xx may have landed). A `Rejected` write changed
//!   nothing and is only cancelled. The inverses are delivered at once, best effort; the relay
//!   retries what fails.
//! - [`GraphUndo::Keep`]: the domain change stays (or is undone only in part), so the graph
//!   must still follow it: the failed entry goes back to the relay, which retries it.
//!
//! Either way the request answers the write's error: 503 `unavailable`, or 500 for a rejected
//! write. If the compensating transaction itself fails, nothing is undone and the failed entry
//! goes back to the relay, so the graph still converges on the domain state.
//!
//! An entry the request path cannot claim (an older change to the same object is still
//! pending, or the relay holds it) is left to the relay, which delivers it in order.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{RelationshipBatch, TenantId};

use crate::error::AppError;
use crate::ports::{OutboxClaim, OutboxId, OutboxState, RebacError, RebacPort};
use crate::uow::{Tx, UnitOfWork};

/// How long delivery may take, and how long a claim holds an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeliveryTiming {
    /// `authz.pyloros.write_timeout_ms`: one graph write on the request path, and how long the
    /// relay leaves a fresh entry to the request path.
    pub write_timeout: Duration,
    /// The lease of a claim; it outlives the write timeout by a margin, so a lease never
    /// expires while its holder can still finish.
    pub lease: Duration,
}

impl DeliveryTiming {
    /// The lease is twice the write timeout plus 5 s, enough for the write and the two short
    /// transactions around it.
    pub fn from_write_timeout(write_timeout: Duration) -> Self {
        Self {
            write_timeout,
            lease: write_timeout * 2 + Duration::from_secs(5),
        }
    }
}

impl Default for DeliveryTiming {
    fn default() -> Self {
        Self::from_write_timeout(Duration::from_secs(2))
    }
}

/// What a failed delivery does to the graph changes of the operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphUndo {
    /// The domain change is undone, so its relationships are too.
    Revert,
    /// The domain state still needs the relationships: the relay keeps delivering them.
    Keep,
}

/// Undoes an operation's domain change after its relationships could not be delivered.
#[async_trait]
pub trait Compensation: Send + Sync {
    /// Runs in the compensating transaction, which also settles the outbox entries.
    async fn undo(&self, tx: &mut dyn Tx) -> Result<(), AppError>;

    /// What happens to the operation's relationships.
    fn graph(&self) -> GraphUndo {
        GraphUndo::Revert
    }
}

/// Delivers outbox entries to the graph on the request path.
#[derive(Debug, Clone)]
pub struct Relationships {
    /// `None` without a graph (`authz.backend = "postgres"`): entries stay pending until a
    /// deployment with a graph delivers them, and requests do not wait.
    graph: Option<Arc<dyn RebacPort>>,
    uow: Arc<dyn UnitOfWork>,
    timing: DeliveryTiming,
}

/// The one failed write of a delivery.
struct Failure {
    claim: OutboxClaim,
    error: RebacError,
}

/// The entries of one delivery, by what happened to them.
#[derive(Default)]
struct Settled<'a> {
    delivered: Vec<OutboxId>,
    /// Not written by this request: claimed by someone else, or after the failure.
    unsent: Vec<OutboxId>,
    all: &'a [OutboxId],
}

impl Relationships {
    pub fn new(
        graph: Arc<dyn RebacPort>,
        uow: Arc<dyn UnitOfWork>,
        timing: DeliveryTiming,
    ) -> Self {
        Self {
            graph: Some(graph),
            uow,
            timing,
        }
    }

    /// Without a graph: enqueued entries wait for a deployment that has one.
    pub fn without_graph(uow: Arc<dyn UnitOfWork>) -> Self {
        Self {
            graph: None,
            uow,
            timing: DeliveryTiming::default(),
        }
    }

    pub fn timing(&self) -> DeliveryTiming {
        self.timing
    }

    /// Delivers the committed entries `ids` of `tenant` in order. On a failed write, runs
    /// `undo` as described in the module documentation and returns the write's error.
    pub async fn deliver(
        &self,
        tenant: TenantId,
        ids: &[OutboxId],
        undo: &dyn Compensation,
    ) -> Result<(), AppError> {
        let Some(graph) = &self.graph else {
            return Ok(());
        };
        let mut settled = Settled {
            all: ids,
            ..Settled::default()
        };
        for (index, id) in ids.iter().enumerate() {
            let Some(claim) = self.claim(tenant, *id).await? else {
                settled.unsent.push(*id);
                continue;
            };
            match self.write(graph.as_ref(), &claim.entry.batch).await {
                Ok(()) => {
                    self.finish(&claim, Finish::Delivered).await?;
                    settled.delivered.push(*id);
                }
                Err(error) => {
                    settled.unsent.extend_from_slice(&ids[index + 1..]);
                    let failure = Failure { claim, error };
                    return Err(self.compensate(tenant, failure, &settled, undo).await);
                }
            }
        }
        Ok(())
    }

    /// One graph write within the write timeout; a timeout is an unknown outcome.
    async fn write(
        &self,
        graph: &dyn RebacPort,
        batch: &RelationshipBatch,
    ) -> Result<(), RebacError> {
        match tokio::time::timeout(self.timing.write_timeout, graph.write(batch)).await {
            Ok(result) => result,
            Err(_) => Err(RebacError::Unavailable(
                "the relationship write timed out".into(),
            )),
        }
    }

    async fn claim(&self, tenant: TenantId, id: OutboxId) -> Result<Option<OutboxClaim>, AppError> {
        let mut tx = self.uow.begin().await?;
        let claim = tx.outbox().claim(tenant, id, self.timing.lease).await?;
        tx.commit().await?;
        Ok(claim)
    }

    async fn finish(&self, claim: &OutboxClaim, how: Finish<'_>) -> Result<(), AppError> {
        let mut tx = self.uow.begin().await?;
        how.apply(tx.as_mut(), claim).await?;
        tx.commit().await
    }

    /// Undoes the operation and settles its entries; returns the error the request answers.
    async fn compensate(
        &self,
        tenant: TenantId,
        failure: Failure,
        settled: &Settled<'_>,
        undo: &dyn Compensation,
    ) -> AppError {
        if let Ok(inverses) = self.compensating_tx(tenant, &failure, settled, undo).await {
            for id in inverses {
                self.deliver_quietly(tenant, id).await;
            }
        } else {
            // Nothing was undone: the relay delivers the change after all. If this fails too,
            // the lease expires and the relay takes the entry anyway.
            let error = failure.error.to_string();
            let _ = self.finish(&failure.claim, Finish::Failed(&error)).await;
        }
        AppError::from(failure.error)
    }

    /// The compensating transaction; returns the inverse entries it enqueued.
    async fn compensating_tx(
        &self,
        tenant: TenantId,
        failure: &Failure,
        settled: &Settled<'_>,
        undo: &dyn Compensation,
    ) -> Result<Vec<OutboxId>, AppError> {
        let mut tx = self.uow.begin().await?;
        undo.undo(tx.as_mut()).await?;
        let inverses = match undo.graph() {
            GraphUndo::Keep => {
                let error = failure.error.to_string();
                Finish::Failed(&error)
                    .apply(tx.as_mut(), &failure.claim)
                    .await?;
                Vec::new()
            }
            GraphUndo::Revert => self.revert(tx.as_mut(), tenant, failure, settled).await?,
        };
        tx.commit().await?;
        Ok(inverses)
    }

    /// Cancels what was not sent and enqueues the inverse of what reached or may reach the
    /// graph, newest first, so each inverse follows the change it undoes.
    async fn revert(
        &self,
        tx: &mut dyn Tx,
        tenant: TenantId,
        failure: &Failure,
        settled: &Settled<'_>,
    ) -> Result<Vec<OutboxId>, AppError> {
        let cancelled = tx.outbox().cancel(&failure.claim).await?;
        let unknown = matches!(failure.error, RebacError::Unavailable(_));
        let mut to_invert = Vec::new();
        for id in settled.all.iter().rev() {
            let batch = if *id == failure.claim.entry.id {
                (unknown || !cancelled).then(|| failure.claim.entry.batch.clone())
            } else if settled.delivered.contains(id) {
                self.entry_batch(tx, tenant, *id).await?
            } else {
                self.cancel_or_keep(tx, tenant, *id).await?
            };
            to_invert.extend(batch.map(|b| b.inverse()));
        }
        let mut ids = Vec::with_capacity(to_invert.len());
        for batch in &to_invert {
            ids.push(tx.outbox().enqueue(batch).await?);
        }
        Ok(ids)
    }

    async fn entry_batch(
        &self,
        tx: &mut dyn Tx,
        tenant: TenantId,
        id: OutboxId,
    ) -> Result<Option<RelationshipBatch>, AppError> {
        Ok(tx.outbox().get(tenant, id).await?.map(|e| e.batch))
    }

    /// Cancels an entry this request did not send. If someone else holds it or delivered it
    /// already, returns its batch: its inverse must follow it.
    async fn cancel_or_keep(
        &self,
        tx: &mut dyn Tx,
        tenant: TenantId,
        id: OutboxId,
    ) -> Result<Option<RelationshipBatch>, AppError> {
        if let Some(claim) = tx.outbox().claim(tenant, id, self.timing.lease).await?
            && tx.outbox().cancel(&claim).await?
        {
            return Ok(None);
        }
        let entry = tx.outbox().get(tenant, id).await?;
        Ok(entry
            .filter(|e| e.state != OutboxState::Cancelled)
            .map(|e| e.batch))
    }

    /// Delivers one entry without compensation; on failure it goes back to the relay.
    async fn deliver_quietly(&self, tenant: TenantId, id: OutboxId) {
        let Some(graph) = &self.graph else {
            return;
        };
        let Ok(Some(claim)) = self.claim(tenant, id).await else {
            return;
        };
        let outcome = match self.write(graph.as_ref(), &claim.entry.batch).await {
            Ok(()) => self.finish(&claim, Finish::Delivered).await,
            Err(err) => {
                let error = err.to_string();
                self.finish(&claim, Finish::Failed(&error)).await
            }
        };
        // A lost finish only delays the entry: its lease expires and the relay takes it.
        drop(outcome);
    }
}

/// How a claimed entry ends.
#[derive(Debug, Clone, Copy)]
pub(super) enum Finish<'a> {
    Delivered,
    /// Back to pending for the relay, counting an attempt.
    Failed(&'a str),
    /// Back to pending without counting an attempt.
    Released,
}

impl Finish<'_> {
    pub(super) async fn apply(self, tx: &mut dyn Tx, claim: &OutboxClaim) -> Result<(), AppError> {
        let outbox = tx.outbox();
        match self {
            Finish::Delivered => outbox.mark_delivered(claim).await?,
            Finish::Failed(error) => outbox.record_failure(claim, error).await?,
            Finish::Released => outbox.release(claim).await?,
        };
        Ok(())
    }
}
