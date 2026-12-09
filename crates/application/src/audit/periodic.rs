//! The `audit.verify` singleton: periodic, incremental chain verification (phase 7, S14).
//!
//! Every [`VERIFY_INTERVAL`] the holder runs [`verify_chain`] for each tenant from the position
//! its previous run reached, recorded through [`AuditVerifyProgress`] so it survives restarts
//! and leader changes. The position is the newest verified entry a signed checkpoint covers:
//! entries not yet signed are verified again on every run until a checkpoint covers them, so
//! the checkpoint-age rule keeps applying to them. Before each run the entry at the position is
//! compared with the hash recorded with it, so an edit of the entry the run links to is caught
//! too. Anchors (phase 6, C14) are not checked here: that needs a gateway round trip and stays
//! in `rustdrive admin audit verify`.
//!
//! A failed run is counted through [`VerifyFailures`] (the binary feeds
//! `rustdrive_audit_verify_failures_total{reason}`) on every run while the chain stays broken,
//! so the alert keeps firing. The hidden, audited `audit.verify_failed` event naming the
//! tenant's failing sequence is written once per distinct failure, not on every run. The
//! position does not move past a failure.

use std::fmt;
use std::sync::Arc;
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

/// Why a chain failed: the `reason` label of `rustdrive_audit_verify_failures_total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FailureReason {
    /// An entry's hash does not match its content, or a verified entry changed.
    Hash,
    /// An entry does not link to its predecessor's hash.
    Link,
    /// An entry is missing: a gap, a checkpoint past the head, or a verified entry deleted.
    Missing,
    /// A checkpoint does not match its entry, names an untrusted key or does not verify.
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

    /// Records `progress` for its tenant, replacing what was there.
    async fn save(&self, progress: &VerifyProgress) -> Result<(), AppError>;
}

/// Reports failed runs: the binary logs them and feeds
/// `rustdrive_audit_verify_failures_total{reason}`.
pub trait VerifyFailures: Send + Sync + fmt::Debug {
    fn failed(&self, tenant: TenantId, broken: &Broken);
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

/// The `audit.verify` singleton.
#[derive(Debug)]
pub struct PeriodicVerify {
    ports: PeriodicVerifyPorts,
}

impl PeriodicVerify {
    pub const fn new(ports: PeriodicVerifyPorts) -> Self {
        Self { ports }
    }

    /// Verifies one tenant from its recorded position and records the outcome.
    pub async fn verify_tenant(&self, current: &VerifyProgress) -> Result<VerifyStatus, AppError> {
        let now = self.ports.clock.now();
        let outcome = match self.anchor_broken(current).await? {
            Some(broken) => Err(broken),
            None => self.run(current, now).await?,
        };
        match outcome {
            Ok(next) => {
                self.ports.progress.save(&next).await?;
                Ok(next.status)
            }
            Err(broken) => self.fail(current, broken).await,
        }
    }

    /// The entry at the recorded position must still be there with the recorded hash: the
    /// run trusts it as the link of its first entry.
    async fn anchor_broken(&self, current: &VerifyProgress) -> Result<Option<Broken>, AppError> {
        let Some(hash) = &current.verified_hash else {
            return Ok(None);
        };
        let seq = current.verified_seq;
        let page = PageRequest::first(1);
        let found = self.ports.audit.entries(current.tenant, seq, &page).await?;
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
            Some(_) => None,
        })
    }

    /// Verifies from the position on; the next position on success.
    async fn run(
        &self,
        current: &VerifyProgress,
        now: Timestamp,
    ) -> Result<Result<VerifyProgress, Broken>, AppError> {
        let p = &self.ports;
        let (tenant, from) = (current.tenant, current.verified_seq + 1);
        let report = verify_chain(&*p.audit, &*p.kms, &p.policy, tenant, from, now).await?;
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
        if let Some(signed) = self
            .newest_signed(tenant, from, report.checked_through)
            .await?
        {
            next.verified_seq = signed.seq;
            next.verified_hash = Some(signed.entry_hash);
        }
        Ok(Ok(next))
    }

    /// The newest checkpoint among the entries this run verified.
    async fn newest_signed(
        &self,
        tenant: TenantId,
        from: i64,
        through: Option<i64>,
    ) -> Result<Option<Checkpoint>, AppError> {
        let Some(through) = through else {
            return Ok(None);
        };
        let checkpoints = self.ports.audit.checkpoints(tenant, from).await?;
        Ok(checkpoints
            .into_iter()
            .filter(|c| c.seq <= through)
            .max_by_key(|c| c.seq))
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
        tx.events().append(&event).await?;
        tx.commit().await
    }
}

#[async_trait]
impl SingletonTask for PeriodicVerify {
    fn name(&self) -> &str {
        VERIFY_NAME
    }

    fn interval(&self) -> Duration {
        VERIFY_INTERVAL
    }

    /// One run over every tenant; stops between tenants once the lock is lost.
    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        for progress in self.ports.progress.all().await? {
            if !guard.still_held().await {
                break;
            }
            self.verify_tenant(&progress).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "periodic_tests.rs"]
mod tests;
