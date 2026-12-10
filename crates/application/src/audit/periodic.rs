//! The `audit.verify` singleton: periodic, incremental chain verification (phase 7, S14).
//!
//! Every [`VERIFY_INTERVAL`] the holder runs [`verify_chain`] for each tenant from the position
//! its previous run reached, recorded through [`AuditVerifyProgress`] so it survives restarts
//! and leader changes. The position is the newest verified entry a signed checkpoint covers:
//! entries not yet signed are verified again on every run until a checkpoint covers them, so
//! the checkpoint-age rule keeps applying to them.
//!
//! The position is only trusted as far as a signature backs it. Each run starts *at* the
//! position: the entry there must still have the recorded hash, a checkpoint at it must sign
//! that hash, and the run re-checks the entry's hash and the checkpoint's signature. A position
//! rewritten in the table (by the API role, the owner or a superuser) to a forged entry
//! therefore fails, since nobody without the signing key can sign it. An edit *before* the
//! position is not re-read by an incremental run; a full sweep from sequence 1 finds it. A
//! process runs one on its first tick as holder (after a restart or a leader change) and then
//! every [`FULL_SWEEP_INTERVAL`]; `rustdrive admin audit verify` and the anchors (phase 6, C14,
//! which need a gateway round trip and are not checked here) cover the time in between.
//!
//! A failed run is counted through [`VerifyFailures`] (the binary feeds
//! `rustdrive_audit_verify_failures_total{reason}`) on every run while the chain stays broken,
//! so the alert keeps firing. The hidden, audited `audit.verify_failed` event naming the
//! tenant's failing sequence is written once per distinct failure, not on every run. The
//! position does not move past a failure. A tenant whose run ends in an error (not a verdict)
//! is reported through [`VerifyFailures::unverified`] and does not stop the other tenants.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{EventKind, NewEvent, TenantId, Timestamp};

use crate::audit::verify::{VerifyPolicy, verify_chain};
use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::audit_log::Checkpoint;
use crate::ports::clock::Clock;
use crate::ports::page::PageRequest;
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::{AuditLog, Kms};
use crate::uow::UnitOfWork;

/// The singleton's lock name.
pub const VERIFY_NAME: &str = "audit.verify";
/// Pause between two runs.
pub const VERIFY_INTERVAL: Duration = Duration::from_mins(15);
/// How often a run re-reads every chain from its first entry; a new holder starts with one.
pub const FULL_SWEEP_INTERVAL: Duration = Duration::from_hours(24);

/// Why a chain failed: the `reason` label of `rustdrive_audit_verify_failures_total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FailureReason {
    /// An entry's hash does not match its content, or a verified entry changed.
    Hash,
    /// An entry does not link to its predecessor's hash.
    Link,
    /// An entry is missing: a gap, a checkpoint past the head, or a verified entry deleted.
    Missing,
    /// A checkpoint does not match its entry, names an untrusted key or does not verify, or
    /// the recorded position has no checkpoint signing it.
    Checkpoint,
    /// Too many or too old entries have no signed checkpoint.
    Coverage,
    /// Any other failure verification reports.
    Other,
}

impl FailureReason {
    pub const ALL: [Self; 6] = [
        Self::Hash,
        Self::Link,
        Self::Missing,
        Self::Checkpoint,
        Self::Coverage,
        Self::Other,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hash => "hash",
            Self::Link => "link",
            Self::Missing => "missing",
            Self::Checkpoint => "checkpoint",
            Self::Coverage => "coverage",
            Self::Other => "other",
        }
    }

    pub fn parse(label: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.as_str() == label)
    }

    /// Classifies the reason text of a failed [`VerifyReport`](crate::audit::VerifyReport).
    /// The tests drive the verifier through every failure path, so a reworded message that
    /// would fall through to [`FailureReason::Other`] fails them.
    pub fn of_report(reason: &str) -> Self {
        if reason.contains("no signed checkpoint") {
            Self::Coverage
        } else if reason.contains("missing") {
            Self::Missing
        } else if reason.starts_with("checkpoint") {
            Self::Checkpoint
        } else if reason.starts_with("prev_hash") {
            Self::Link
        } else if reason.starts_with("entry hash") {
            Self::Hash
        } else {
            Self::Other
        }
    }
}

impl fmt::Display for FailureReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The outcome of a tenant's last run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyStatus {
    Ok,
    Failed { seq: i64, reason: FailureReason },
}

/// How far a tenant's chain has been verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyProgress {
    pub tenant: TenantId,
    /// The newest verified entry a signed checkpoint covers; 0 before the first one.
    pub verified_seq: i64,
    /// That entry's hash; `None` exactly when `verified_seq` is 0.
    pub verified_hash: Option<Vec<u8>>,
    /// When a run last passed.
    pub verified_at: Option<Timestamp>,
    pub status: VerifyStatus,
}

impl VerifyProgress {
    /// A tenant never verified: the next run starts at sequence 1.
    pub const fn start(tenant: TenantId) -> Self {
        Self {
            tenant,
            verified_seq: 0,
            verified_hash: None,
            verified_at: None,
            status: VerifyStatus::Ok,
        }
    }
}

/// The recorded positions (`audit_verify_progress`), outside the append-only audit tables.
#[async_trait]
pub trait AuditVerifyProgress: Send + Sync + fmt::Debug {
    /// Every tenant in tenant order, with [`VerifyProgress::start`] for one never verified.
    async fn all(&self) -> Result<Vec<VerifyProgress>, AppError>;

    /// Records `progress` for its tenant, replacing what was there. Nothing is recorded for a
    /// tenant the shard no longer holds `active` (phase 8, T5): it is verified where it is.
    async fn save(&self, progress: &VerifyProgress) -> Result<(), AppError>;
}

/// Reports failed runs: the binary logs them and feeds
/// `rustdrive_audit_verify_failures_total{reason}`.
pub trait VerifyFailures: Send + Sync + fmt::Debug {
    fn failed(&self, tenant: TenantId, broken: &Broken);

    /// A tenant whose run ended in an error rather than a verdict; the others still run.
    fn unverified(&self, tenant: TenantId, error: &AppError);
}

/// What the singleton reads and writes.
#[derive(Debug, Clone)]
pub struct PeriodicVerifyPorts {
    /// The chain, read over the API role (which may read the audit tables, never write them).
    pub audit: Arc<dyn AuditLog>,
    /// Public keys of the checkpoint signatures.
    pub kms: Arc<dyn Kms>,
    /// Writes the `audit.verify_failed` events.
    pub uow: Arc<dyn UnitOfWork>,
    pub progress: Arc<dyn AuditVerifyProgress>,
    pub failures: Arc<dyn VerifyFailures>,
    pub clock: Arc<dyn Clock>,
    pub policy: VerifyPolicy,
}

/// A broken chain: the first failing sequence, its reason and the verifier's explanation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Broken {
    pub seq: i64,
    pub reason: FailureReason,
    pub detail: String,
}

/// Where a run starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sweep {
    /// At the recorded position.
    Incremental,
    /// At sequence 1: every entry is read again.
    Full,
}

/// The `audit.verify` singleton.
#[derive(Debug)]
pub struct PeriodicVerify {
    ports: PeriodicVerifyPorts,
    /// The chain on the read pool, tried before [`PeriodicVerifyPorts::audit`].
    replica: Option<Arc<dyn AuditLog>>,
    /// When this process last finished a full sweep; `None` before its first, so a new holder
    /// (a restart, a leader change) starts with one.
    last_full: Mutex<Option<Timestamp>>,
}

impl PeriodicVerify {
    pub const fn new(ports: PeriodicVerifyPorts) -> Self {
        Self {
            ports,
            replica: None,
            last_full: Mutex::new(None),
        }
    }

    /// Reads the chain from `replica` first; failures there are checked on the primary.
    #[must_use]
    pub fn reading_from(mut self, replica: Arc<dyn AuditLog>) -> Self {
        self.replica = Some(replica);
        self
    }

    fn sweep_due(&self, now: Timestamp) -> Sweep {
        let last = *self
            .last_full
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match last {
            Some(at) if now - at < FULL_SWEEP_INTERVAL => Sweep::Incremental,
            _ => Sweep::Full,
        }
    }

    /// Verifies one tenant and records the outcome.
    async fn verify_tenant(
        &self,
        current: &VerifyProgress,
        sweep: Sweep,
    ) -> Result<VerifyStatus, AppError> {
        let now = self.ports.clock.now();
        let from = match sweep {
            Sweep::Full => 1,
            Sweep::Incremental => current.verified_seq.max(1),
        };
        let on_replica = match &self.replica {
            Some(replica) => Some(self.check(&**replica, current, from, now).await),
            None => None,
        };
        let outcome = match on_replica {
            Some(Ok(Ok(next))) => Ok(next),
            _ => self.check(&*self.ports.audit, current, from, now).await?,
        };
        match outcome {
            Ok(next) => {
                self.ports.progress.save(&next).await?;
                Ok(next.status)
            }
            Err(broken) => self.fail(current, broken).await,
        }
    }

    /// Verifies the chain `audit` reads from `from` on: the next position, or what broke.
    async fn check(
        &self,
        audit: &dyn AuditLog,
        current: &VerifyProgress,
        from: i64,
        now: Timestamp,
    ) -> Result<Result<VerifyProgress, Broken>, AppError> {
        // Read before `verify_chain` reads its own: checkpoints are append-only, so the run
        // checks every one of these up to the last entry it verifies, and only those may
        // become the next position.
        let checkpoints = audit.checkpoints(current.tenant, from).await?;
        match position_broken(audit, current, &checkpoints).await? {
            Some(broken) => Ok(Err(broken)),
            None => self.run(audit, current, from, &checkpoints, now).await,
        }
    }

    /// Verifies from `from` on; the next position on success.
    async fn run(
        &self,
        audit: &dyn AuditLog,
        current: &VerifyProgress,
        from: i64,
        checkpoints: &[Checkpoint],
        now: Timestamp,
    ) -> Result<Result<VerifyProgress, Broken>, AppError> {
        let p = &self.ports;
        let report = verify_chain(audit, &*p.kms, &p.policy, current.tenant, from, now).await?;
        if let Some(seq) = report.first_failed_seq {
            let detail = report.reason.unwrap_or_default();
            let reason = FailureReason::of_report(&detail);
            return Ok(Err(Broken {
                seq,
                reason,
                detail,
            }));
        }
        let mut next = VerifyProgress {
            verified_at: Some(now),
            status: VerifyStatus::Ok,
            ..current.clone()
        };
        if let Some(signed) = newest_verified(checkpoints, report.checked_through) {
            next.verified_seq = signed.seq;
            next.verified_hash = Some(signed.entry_hash.clone());
        }
        Ok(Ok(next))
    }

    /// Counts the failure, writes `audit.verify_failed` unless this failure was already
    /// reported, and keeps the position.
    async fn fail(
        &self,
        current: &VerifyProgress,
        broken: Broken,
    ) -> Result<VerifyStatus, AppError> {
        let (tenant, seq, reason) = (current.tenant, broken.seq, broken.reason);
        self.ports.failures.failed(tenant, &broken);
        let status = VerifyStatus::Failed { seq, reason };
        if current.status != status {
            self.record_event(tenant, &broken).await?;
        }
        let failed = VerifyProgress {
            status: status.clone(),
            ..current.clone()
        };
        self.ports.progress.save(&failed).await?;
        Ok(status)
    }

    /// The hidden, audited `audit.verify_failed` event, with no actor: the system found it.
    async fn record_event(&self, tenant: TenantId, broken: &Broken) -> Result<(), AppError> {
        let event = NewEvent::new(tenant, EventKind::AuditVerifyFailed, None)
            .field("seq", broken.seq)
            .field("reason", broken.reason.as_str())
            .field("detail", broken.detail.as_str());
        let mut tx = self.ports.uow.begin().await?;
        // A tenant the shard no longer holds `active` is verified where it is (phase 8, T5).
        if !tx.gate_tenant(tenant, false).await? {
            return Ok(());
        }
        tx.events().append(&event).await?;
        tx.commit().await
    }
}

/// The entry at the recorded position must still be there with the recorded hash, and a
/// checkpoint at it must sign that hash (the run then checks the signature).
async fn position_broken(
    audit: &dyn AuditLog,
    current: &VerifyProgress,
    checkpoints: &[Checkpoint],
) -> Result<Option<Broken>, AppError> {
    let Some(hash) = &current.verified_hash else {
        return Ok(None);
    };
    let seq = current.verified_seq;
    let page = PageRequest::first(1);
    let found = audit.entries(current.tenant, seq, &page).await?;
    let found = found.items.into_iter().find(|e| e.seq == seq);
    Ok(match found {
        None => Some(Broken {
            seq,
            reason: FailureReason::Missing,
            detail: format!("verified entry {seq} is missing"),
        }),
        Some(entry) if entry.entry_hash != *hash => Some(Broken {
            seq,
            reason: FailureReason::Hash,
            detail: format!("entry {seq} changed after it was verified"),
        }),
        Some(_) => unsigned_position(seq, hash, checkpoints),
    })
}

/// A failure unless a checkpoint at the position signs the recorded hash.
fn unsigned_position(seq: i64, hash: &[u8], checkpoints: &[Checkpoint]) -> Option<Broken> {
    let detail = match checkpoints.iter().find(|c| c.seq == seq) {
        None => format!("verified entry {seq} has no checkpoint"),
        Some(c) if c.entry_hash != hash => {
            format!("the checkpoint of verified entry {seq} does not sign the recorded hash")
        }
        Some(_) => return None,
    };
    Some(Broken {
        seq,
        reason: FailureReason::Checkpoint,
        detail,
    })
}

/// The newest checkpoint of the snapshot among the entries the run verified.
fn newest_verified(checkpoints: &[Checkpoint], through: Option<i64>) -> Option<&Checkpoint> {
    let through = through?;
    checkpoints
        .iter()
        .filter(|c| c.seq <= through)
        .max_by_key(|c| c.seq)
}

#[async_trait]
impl SingletonTask for PeriodicVerify {
    fn name(&self) -> &str {
        VERIFY_NAME
    }

    fn interval(&self) -> Duration {
        VERIFY_INTERVAL
    }

    /// One run over every tenant; stops between tenants once the lock is lost. A tenant that
    /// cannot be verified (an unreachable KMS, an unreadable row) does not stop the others: it
    /// is reported, and the tick fails with the first such error once all were tried.
    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        let started = self.ports.clock.now();
        let sweep = self.sweep_due(started);
        let mut first_error = None;
        for progress in self.ports.progress.all().await? {
            if !guard.still_held().await {
                return first_error.map_or(Ok(()), Err);
            }
            if let Err(error) = self.verify_tenant(&progress, sweep).await {
                self.ports.failures.unverified(progress.tenant, &error);
                first_error.get_or_insert(error);
            }
        }
        if sweep == Sweep::Full {
            *self
                .last_full
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(started);
        }
        first_error.map_or(Ok(()), Err)
    }
}

#[cfg(test)]
#[path = "periodic_tests.rs"]
mod tests;
