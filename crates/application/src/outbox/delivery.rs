//! Delivery on the request path and compensation (design D-2.4).
//!
//! A use case enqueues its relationship batches with [`super::enqueue`] inside its unit of
//! work, commits, then calls [`Relationships::deliver`] with a [`Compensation`] that knows how
//! to undo its domain change. Each entry is claimed, written to the graph within
//! `authz.pyloros.write_timeout_ms` and marked delivered. When a write fails:
//!
//! The compensation first locks the rows the operation changed and checks they still hold
//! what it wrote. It answers what it did:
//!
//! - [`GraphUndo::Revert`]: it undid the domain rows, so the compensating transaction also
//!   cancels the entries not delivered yet and enqueues the inverse of every entry that
//!   reached (or may have reached) the graph: the delivered ones, and the failed one when its
//!   outcome is unknown (`Unavailable`: a timeout or a 5xx may have landed). A `Rejected` write
//!   changed nothing and is only cancelled. The inverses are delivered at once, best effort;
//!   the relay retries what fails. Because the rows still held what the operation wrote, every
//!   later entry for the same objects that is still to be delivered was enqueued by this
//!   compensation, so the inverse cannot overtake or undo a later change.
//! - [`GraphUndo::Keep`]: the domain change stays (or is undone only in part), for example
//!   because a later change already built on it. The graph must still follow it: the failed
//!   entry goes back to the relay, which delivers it before the later entries in commit order.
//!
//! Either way the request answers the write's error: 503 `unavailable`, or 500 for a rejected
//! write. If the compensating transaction itself fails, nothing is undone and the failed entry
//! goes back to the relay, so the graph still converges on the domain state.
//!
//! A failed write that goes back to the relay waits [`retry_after`] its attempts (exponential
//! backoff); a rejected one is marked `failed` instead, since sending it again cannot help.
//!
//! An entry the request path cannot claim (an older change to the same object is still
//! pending, or the relay holds it) is left to the relay, which delivers it in order.
//! [`Relationships::deliver_in_force`] waits for it instead, for changes that must be in force
//! when the request answers (a revocation): it claims the entry once the older change is
//! delivered, or sees the relay deliver it, within the claim lease; past that it treats the
//! entry like an unknown outcome (compensation and 503).
//!
//! Other nodes drop their cached decisions on the domain change's own event, which the bus
//! carries at the commit, a write timeout at most before the delivery here. Entries delivered
//! later by the relay are announced by the relay itself.

use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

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

/// What a compensation did, and so what happens to the operation's graph changes.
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
    /// Runs in the compensating transaction, which also settles the outbox entries. Undoes the
    /// domain change and answers [`GraphUndo::Revert`] only while the locked rows still hold
    /// what the operation wrote; otherwise leaves them and answers [`GraphUndo::Keep`].
    async fn undo(&self, tx: &mut dyn Tx) -> Result<GraphUndo, AppError>;
}

/// The longest wait between two attempts of an entry.
const MAX_RETRY: Duration = Duration::from_mins(5);

/// How long the relay waits after an entry's `attempts`-th failure: 1 s, doubling, at most
/// 5 minutes.
pub fn retry_after(attempts: u32) -> Duration {
    Duration::from_secs(1u64 << attempts.min(9)).min(MAX_RETRY)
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

/// How often [`Relationships::deliver_in_force`] looks again at an entry it cannot claim.
const CLAIM_POLL: Duration = Duration::from_millis(50);

/// The one failed write of a delivery. `claim` is `None` when the entry could not be claimed
/// in time: it was never written by this request.
struct Failure {
    claim: Option<OutboxClaim>,
    error: RebacError,
}

/// An entry the request path tried to claim.
enum Claimed {
    Mine(OutboxClaim),
    /// Someone else delivered it.
    Delivered,
    /// Left to the relay ([`Relationships::deliver`]), or not claimable in time
    /// ([`Relationships::deliver_in_force`]: then `error` says why).
    Not(Option<RebacError>),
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
    /// `undo` as described in the module documentation and returns the write's error. An entry
    /// it cannot claim is left to the relay.
    pub async fn deliver(
        &self,
        tenant: TenantId,
        ids: &[OutboxId],
        undo: &dyn Compensation,
    ) -> Result<(), AppError> {
        self.deliver_all(tenant, ids, undo, false).await
    }

    /// Like [`Self::deliver`], but returns only once every entry reached the graph: an entry
    /// behind an older pending change, or held by the relay, is waited for until the claim
    /// lease runs out, then compensated like an unknown outcome (503).
    pub async fn deliver_in_force(
        &self,
        tenant: TenantId,
        ids: &[OutboxId],
        undo: &dyn Compensation,
    ) -> Result<(), AppError> {
        self.deliver_all(tenant, ids, undo, true).await
    }

    async fn deliver_all(
        &self,
        tenant: TenantId,
        ids: &[OutboxId],
        undo: &dyn Compensation,
        wait: bool,
    ) -> Result<(), AppError> {
        let Some(graph) = &self.graph else {
            return Ok(());
        };
        let mut settled = Settled {
            all: ids,
            ..Settled::default()
        };
        for (index, id) in ids.iter().enumerate() {
            let claim = match self.claim_entry(tenant, *id, wait).await? {
                Claimed::Mine(claim) => claim,
                Claimed::Delivered => {
                    settled.delivered.push(*id);
                    continue;
                }
                Claimed::Not(None) => {
                    settled.unsent.push(*id);
                    continue;
                }
                Claimed::Not(Some(error)) => {
                    settled.unsent.extend_from_slice(&ids[index..]);
                    let failure = Failure { claim: None, error };
                    return Err(self.compensate(tenant, failure, &settled, undo).await);
                }
            };
            match self.write(graph.as_ref(), &claim.entry.batch).await {
                Ok(()) => {
                    self.finish(&claim, Finish::Delivered).await?;
                    settled.delivered.push(*id);
                }
                Err(error) => {
                    settled.unsent.extend_from_slice(&ids[index + 1..]);
                    let failure = Failure {
                        claim: Some(claim),
                        error,
                    };
                    return Err(self.compensate(tenant, failure, &settled, undo).await);
                }
            }
        }
        Ok(())
    }

    /// Claims `id`; with `wait`, keeps trying until the claim lease from now runs out.
    async fn claim_entry(
        &self,
        tenant: TenantId,
        id: OutboxId,
        wait: bool,
    ) -> Result<Claimed, AppError> {
        let deadline = Instant::now() + self.timing.lease;
        loop {
            if let Some(claim) = self.claim(tenant, id).await? {
                return Ok(Claimed::Mine(claim));
            }
            if !wait {
                return Ok(Claimed::Not(None));
            }
            let state = self.entry_state(tenant, id).await?;
            match state {
                Some(OutboxState::Delivered) => return Ok(Claimed::Delivered),
                Some(OutboxState::Pending) if Instant::now() < deadline => {
                    tokio::time::sleep(CLAIM_POLL).await;
                }
                Some(OutboxState::Pending) => {
                    let why = "an older relationship change is still pending";
                    return Ok(Claimed::Not(Some(RebacError::Unavailable(why.into()))));
                }
                _ => {
                    let why = "the relationship change was not delivered";
                    return Ok(Claimed::Not(Some(RebacError::Rejected(why.into()))));
                }
            }
        }
    }

    async fn entry_state(
        &self,
        tenant: TenantId,
        id: OutboxId,
    ) -> Result<Option<OutboxState>, AppError> {
        let mut tx = self.uow.begin().await?;
        let entry = tx.outbox().get(tenant, id).await?;
        tx.commit().await?;
        Ok(entry.map(|e| e.state))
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
        } else if let Some(claim) = &failure.claim {
            // Nothing was undone: the relay delivers the change after all. If this fails too,
            // the lease expires and the relay takes the entry anyway.
            let _ = self.finish(claim, Finish::Failed(&failure.error)).await;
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
        let inverses = match undo.undo(tx.as_mut()).await? {
            GraphUndo::Keep => {
                if let Some(claim) = &failure.claim {
                    Finish::Failed(&failure.error)
                        .apply(tx.as_mut(), claim)
                        .await?;
                }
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
        let failed = match &failure.claim {
            Some(claim) => Some((claim, tx.outbox().cancel(claim).await?)),
            None => None,
        };
        let unknown = matches!(failure.error, RebacError::Unavailable(_));
        let mut to_invert = Vec::new();
        for id in settled.all.iter().rev() {
            let batch = match failed {
                Some((claim, cancelled)) if *id == claim.entry.id => {
                    (unknown || !cancelled).then(|| claim.entry.batch.clone())
                }
                _ if settled.delivered.contains(id) => self.entry_batch(tx, tenant, *id).await?,
                _ => self.cancel_or_keep(tx, tenant, *id).await?,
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
    /// already, returns its batch: its inverse must follow it. A cancelled or failed entry
    /// never reached the graph.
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
            .filter(|e| !matches!(e.state, OutboxState::Cancelled | OutboxState::Failed))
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
            Err(err) => self.finish(&claim, Finish::Failed(&err)).await,
        };
        // A lost finish only delays the entry: its lease expires and the relay takes it.
        drop(outcome);
    }
}

/// How a claimed entry ends.
#[derive(Debug, Clone, Copy)]
pub(super) enum Finish<'a> {
    Delivered,
    /// A failed write, counting an attempt: a rejected batch is marked failed (sending it
    /// again cannot help); an unknown outcome goes back to pending for the relay, which
    /// retries it after [`retry_after`].
    Failed(&'a RebacError),
    /// Back to pending without counting an attempt.
    Released,
}

impl Finish<'_> {
    pub(super) async fn apply(self, tx: &mut dyn Tx, claim: &OutboxClaim) -> Result<(), AppError> {
        let outbox = tx.outbox();
        match self {
            Finish::Delivered => outbox.mark_delivered(claim).await?,
            Finish::Failed(err @ RebacError::Rejected(_)) => {
                outbox.mark_failed(claim, &err.to_string()).await?
            }
            Finish::Failed(err @ RebacError::Unavailable(_)) => {
                let wait = retry_after(claim.entry.attempts);
                outbox.record_failure(claim, &err.to_string(), wait).await?
            }
            Finish::Released => outbox.release(claim).await?,
        };
        Ok(())
    }
}
