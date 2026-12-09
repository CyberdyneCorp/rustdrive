//! `audit.verify` against the in-memory fakes: incremental runs, persisted positions, failure
//! counting and the `audit.verify_failed` event.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use ed25519_dalek::{Signer, SigningKey};
use rustdrive_domain::{Event, EventKind, EventSeq, NewEvent, SubjectId, TenantId};
use uuid::Uuid;

use super::*;
use crate::audit::chain::compute_hash;
use crate::audit::checkpoint::CheckpointPolicy;
use crate::audit::writer::{AuditWriter, WriterSettings};
use crate::fakes::{FakeAuditLog, FakeClock, FakeKms, FakeSingletonLock, FakeUnitOfWork};
use crate::ports::kms::{KeyMaterial, KmsKeyId};

const KEY: &str = "audit-key";
/// Entries per checkpoint of the test writer.
const EVERY: u64 = 4;

fn tenant(n: u128) -> TenantId {
    TenantId::from_uuid(Uuid::from_u128(n))
}

/// A KMS that really signs with Ed25519 (`FakeKms` does not), so checkpoints verify.
#[derive(Debug)]
struct Ed25519Kms(SigningKey);

#[async_trait]
impl Kms for Ed25519Kms {
    async fn wrap(&self, key: &KmsKeyId, plaintext: &KeyMaterial) -> Result<Vec<u8>, AppError> {
        FakeKms.wrap(key, plaintext).await
    }

    async fn unwrap(&self, key: &KmsKeyId, wrapped: &[u8]) -> Result<KeyMaterial, AppError> {
        FakeKms.unwrap(key, wrapped).await
    }

    async fn random(&self, len: usize) -> Result<KeyMaterial, AppError> {
        FakeKms.random(len).await
    }

    async fn sign(&self, _key: &KmsKeyId, message: &[u8]) -> Result<Vec<u8>, AppError> {
        Ok(self.0.sign(message).to_bytes().to_vec())
    }

    async fn public_key(&self, _key: &KmsKeyId) -> Result<Vec<u8>, AppError> {
        Ok(self.0.verifying_key().to_bytes().to_vec())
    }
}

/// `audit_verify_progress` in memory; every tenant in `tenants` is listed.
#[derive(Debug, Default)]
struct MemoryProgress {
    tenants: Vec<TenantId>,
    rows: Mutex<BTreeMap<TenantId, VerifyProgress>>,
}

impl MemoryProgress {
    fn of(&self, tenant: TenantId) -> Option<VerifyProgress> {
        self.rows
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&tenant)
            .cloned()
    }
}

#[async_trait]
impl AuditVerifyProgress for MemoryProgress {
    async fn all(&self) -> Result<Vec<VerifyProgress>, AppError> {
        let rows = self.rows.lock().unwrap_or_else(PoisonError::into_inner);
        let all = self.tenants.iter().map(|t| {
            rows.get(t)
                .cloned()
                .unwrap_or_else(|| VerifyProgress::start(*t))
        });
        Ok(all.collect())
    }

    async fn save(&self, progress: &VerifyProgress) -> Result<(), AppError> {
        let mut rows = self.rows.lock().unwrap_or_else(PoisonError::into_inner);
        rows.insert(progress.tenant, progress.clone());
        Ok(())
    }
}

#[derive(Debug, Default)]
struct CountedFailures(Mutex<Vec<FailureReason>>);

impl CountedFailures {
    fn seen(&self) -> Vec<FailureReason> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl VerifyFailures for CountedFailures {
    fn failed(&self, _tenant: TenantId, broken: &Broken) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(broken.reason);
    }
}

/// A guard that reports the lock lost after `held` checks.
#[derive(Debug)]
struct LostAfter(usize);

#[async_trait]
impl SingletonGuard for LostAfter {
    async fn still_held(&mut self) -> bool {
        let held = self.0 > 0;
        self.0 = self.0.saturating_sub(1);
        held
    }

    async fn release(self: Box<Self>) -> Result<(), AppError> {
        Ok(())
    }
}

struct Harness {
    log: Arc<FakeAuditLog>,
    kms: Arc<Ed25519Kms>,
    clock: Arc<FakeClock>,
    uow: Arc<FakeUnitOfWork>,
    progress: Arc<MemoryProgress>,
    failures: Arc<CountedFailures>,
    next_event: Mutex<i64>,
}

impl Harness {
    fn new(tenants: &[TenantId]) -> Self {
        let clock = Arc::new(FakeClock::default());
        Self {
            log: Arc::new(FakeAuditLog::default()),
            kms: Arc::new(Ed25519Kms(SigningKey::from_bytes(&[7; 32]))),
            uow: Arc::new(FakeUnitOfWork::new(clock.clone())),
            clock,
            progress: Arc::new(MemoryProgress {
                tenants: tenants.to_vec(),
                rows: Mutex::default(),
            }),
            failures: Arc::default(),
            next_event: Mutex::new(1),
        }
    }

    fn settings() -> WriterSettings {
        WriterSettings {
            batch: 3,
            checkpoints: CheckpointPolicy {
                every_entries: EVERY,
                every: Duration::from_hours(1),
            },
            signing_key: KmsKeyId(KEY.into()),
        }
    }

    /// The bounds of the test writer, trusting its key.
    fn policy() -> VerifyPolicy {
        let s = Self::settings();
        VerifyPolicy::for_writer(s.checkpoints, s.batch, [KEY.to_owned()])
    }

    /// Appends `n` audited events of `tenant` to its chain, signing due heads.
    async fn chain(&self, tenant: TenantId, n: i64) {
        for _ in 0..n {
            let seq = {
                let mut next = self.next_event.lock().unwrap();
                *next += 1;
                *next - 1
            };
            let new = NewEvent::new(tenant, EventKind::AuthzDenied, Some(SubjectId::new("eve")))
                .field("target", format!("n-{seq}"));
            self.log
                .push_event(Event::stored(EventSeq(seq), self.clock.now(), new));
        }
        let writer = AuditWriter::new(
            self.log.clone(),
            Arc::new(FakeSingletonLock::default()),
            self.kms.clone(),
            self.clock.clone(),
            Self::settings(),
        );
        writer.tick().await.unwrap();
    }

    /// A fresh singleton over the shared stores, as after a restart or a leader change.
    fn verifier(&self) -> PeriodicVerify {
        PeriodicVerify::new(PeriodicVerifyPorts {
            audit: self.log.clone(),
            kms: self.kms.clone(),
            uow: self.uow.clone(),
            progress: self.progress.clone(),
            failures: self.failures.clone(),
            clock: self.clock.clone(),
            policy: Self::policy(),
        })
    }

    async fn tick(&self) {
        let mut guard = LostAfter(usize::MAX);
        self.verifier().tick(&mut guard).await.unwrap();
    }

    fn progress(&self, tenant: TenantId) -> VerifyProgress {
        self.progress.of(tenant).expect("progress recorded")
    }

    fn entry(&self, tenant: TenantId, seq: i64) -> crate::ports::audit_log::AuditEntry {
        let entries = self.log.entries();
        let found = entries.iter().find(|e| e.tenant == tenant && e.seq == seq);
        found.expect("entry").clone()
    }

    /// Edits entry `seq`'s action without fixing its hash.
    fn edit(&self, tenant: TenantId, seq: i64) {
        let mut entry = self.entry(tenant, seq);
        entry.action = "file.created".into();
        self.log.tamper(entry);
    }

    async fn failed_events(&self) -> Vec<Event> {
        let state = self.uow.shared_state();
        let state = state.lock().await;
        let events = state.events.events.iter();
        events
            .filter(|e| e.kind == EventKind::AuditVerifyFailed)
            .cloned()
            .collect()
    }
}

#[tokio::test]
async fn an_intact_chain_records_the_newest_signed_entry() {
    let a = tenant(0xA);
    let h = Harness::new(&[a]);
    h.chain(a, 10).await;
    h.tick().await;

    let p = h.progress(a);
    assert_eq!(p.status, VerifyStatus::Ok);
    let signed = h.log.all_checkpoints().iter().map(|c| c.seq).max().unwrap();
    assert!((4..=10).contains(&signed), "{signed}");
    assert_eq!(p.verified_seq, signed);
    assert_eq!(p.verified_hash, Some(h.entry(a, signed).entry_hash));
    assert_eq!(p.verified_at, Some(h.clock.now()));
    assert_eq!(h.failures.seen(), []);
    assert_eq!(h.failed_events().await.len(), 0);
}

#[tokio::test]
async fn a_chain_with_no_checkpoint_yet_stays_at_the_start() {
    let a = tenant(0xA);
    let h = Harness::new(&[a]);
    h.chain(a, 2).await;
    h.tick().await;
    let p = h.progress(a);
    assert_eq!((p.verified_seq, p.verified_hash), (0, None));
    assert_eq!(p.status, VerifyStatus::Ok);
    assert_eq!(p.verified_at, Some(h.clock.now()));
}

#[tokio::test]
async fn runs_continue_from_the_recorded_position_across_restarts() {
    let a = tenant(0xA);
    let h = Harness::new(&[a]);
    h.chain(a, 10).await;
    h.tick().await;
    let first = h.progress(a);
    assert!(first.verified_seq > 2);

    // An entry before the position is not read again: a new singleton (a restart) resumes
    // from the recorded position and passes, while a full verification fails at the edit.
    h.edit(a, 2);
    h.chain(a, 6).await;
    h.tick().await;
    let second = h.progress(a);
    assert_eq!(second.status, VerifyStatus::Ok);
    assert!(second.verified_seq > first.verified_seq, "{second:?}");
    let policy = Harness::policy();
    let full = verify_chain(&*h.log, &*h.kms, &policy, a, 1, h.clock.now());
    assert_eq!(full.await.unwrap().first_failed_seq, Some(2));
}

#[tokio::test]
async fn an_edited_entry_counts_a_hash_failure_and_writes_one_event() {
    let a = tenant(0xA);
    let h = Harness::new(&[a]);
    h.chain(a, 6).await;
    h.edit(a, 3);
    h.tick().await;

    let failed = VerifyStatus::Failed {
        seq: 3,
        reason: FailureReason::Hash,
    };
    let p = h.progress(a);
    assert_eq!(p.status, failed);
    assert_eq!(
        p.verified_seq, 0,
        "the position does not move past a failure"
    );
    assert_eq!(h.failures.seen(), [FailureReason::Hash]);
    let events = h.failed_events().await;
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event.tenant, a);
    assert!(event.audited, "audit.verify_failed is always audited");
    assert_eq!(event.actor, None);
    assert_eq!(event.payload["seq"], 3);
    assert_eq!(event.payload["reason"], "hash");

    // Every run counts while the chain stays broken (the alert keeps firing); the event is
    // written once per failure.
    h.tick().await;
    assert_eq!(
        h.failures.seen(),
        [FailureReason::Hash, FailureReason::Hash]
    );
    assert_eq!(h.failed_events().await.len(), 1);
    assert_eq!(h.progress(a).status, failed);
}

#[tokio::test]
async fn an_edit_of_the_verified_entry_is_caught() {
    let a = tenant(0xA);
    let h = Harness::new(&[a]);
    h.chain(a, 10).await;
    h.tick().await;
    let position = h.progress(a).verified_seq;

    // Rehashing the edited entry keeps its successor's link check for a run starting after
    // it; the recorded hash still catches it.
    let mut entry = h.entry(a, position);
    entry.action = "file.created".into();
    entry.entry_hash = compute_hash(&entry).unwrap();
    h.log.tamper(entry);
    h.tick().await;
    let expected = VerifyStatus::Failed {
        seq: position,
        reason: FailureReason::Hash,
    };
    assert_eq!(h.progress(a).status, expected);
    assert_eq!(h.failures.seen(), [FailureReason::Hash]);
    assert_eq!(h.failed_events().await.len(), 1);
}

#[tokio::test]
async fn a_relinked_entry_counts_a_link_failure() {
    let a = tenant(0xA);
    let h = Harness::new(&[a]);
    h.chain(a, 6).await;
    let mut entry = h.entry(a, 5);
    entry.prev_hash = vec![9; 32];
    entry.entry_hash = compute_hash(&entry).unwrap();
    h.log.tamper(entry);
    h.tick().await;
    let expected = VerifyStatus::Failed {
        seq: 5,
        reason: FailureReason::Link,
    };
    assert_eq!(h.progress(a).status, expected);
    assert_eq!(h.failures.seen(), [FailureReason::Link]);
}

#[tokio::test]
async fn a_coverage_failure_clears_once_a_checkpoint_covers_the_entries() {
    let a = tenant(0xA);
    let h = Harness::new(&[a]);
    h.chain(a, 2).await;
    // The writer has not signed for longer than the policy allows.
    h.clock.advance(Duration::from_hours(2));
    h.tick().await;
    let status = h.progress(a).status;
    assert!(
        matches!(
            status,
            VerifyStatus::Failed {
                reason: FailureReason::Coverage,
                ..
            }
        ),
        "{status:?}"
    );
    assert_eq!(h.failed_events().await.len(), 1);

    // The writer signs the head again (its time-based checkpoint): the next run passes.
    h.chain(a, 1).await;
    h.tick().await;
    let p = h.progress(a);
    assert_eq!(p.status, VerifyStatus::Ok);
    assert_eq!(p.verified_seq, 3);
}

#[tokio::test]
async fn every_tenant_is_verified_separately() {
    let (a, b, c) = (tenant(0xA), tenant(0xB), tenant(0xC));
    let h = Harness::new(&[a, b, c]);
    h.chain(a, 8).await;
    h.chain(b, 8).await;
    h.edit(b, 1);
    h.tick().await;
    assert_eq!(h.progress(a).status, VerifyStatus::Ok);
    assert!(matches!(
        h.progress(b).status,
        VerifyStatus::Failed { seq: 1, .. }
    ));
    // A tenant with no chain verifies trivially.
    assert_eq!(h.progress(c).status, VerifyStatus::Ok);
    let events = h.failed_events().await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].tenant, b);
}

#[tokio::test]
async fn a_lost_lock_stops_the_run_between_tenants() {
    let (a, b) = (tenant(0xA), tenant(0xB));
    let h = Harness::new(&[a, b]);
    h.chain(a, 2).await;
    h.chain(b, 2).await;
    h.verifier().tick(&mut LostAfter(1)).await.unwrap();
    assert!(h.progress.of(a).is_some());
    assert_eq!(h.progress.of(b), None);
}

#[test]
fn the_singleton_runs_every_fifteen_minutes() {
    let h = Harness::new(&[]);
    let task = h.verifier();
    assert_eq!(task.name(), "audit.verify");
    assert_eq!(task.interval(), Duration::from_mins(15));
}

#[test]
fn failure_reasons_classify_every_verifier_message() {
    let cases = [
        ("entry 4 is missing", FailureReason::Missing),
        ("entry belongs to another tenant", FailureReason::Other),
        (
            "prev_hash does not match the previous entry's hash",
            FailureReason::Link,
        ),
        ("entry hash does not match its content", FailureReason::Hash),
        (
            "checkpoint hash does not match the entry",
            FailureReason::Checkpoint,
        ),
        (
            "checkpoint is signed with key `x`, which is not an accepted signing key",
            FailureReason::Checkpoint,
        ),
        (
            "checkpoint signature does not verify",
            FailureReason::Checkpoint,
        ),
        (
            "checkpoint 9 signs entries that are missing from 7",
            FailureReason::Missing,
        ),
        (
            "30 entries from seq 1 have no signed checkpoint (at most 8 may)",
            FailureReason::Coverage,
        ),
        (
            "entry 3 is older than 3900s and no signed checkpoint covers it",
            FailureReason::Coverage,
        ),
    ];
    for (text, reason) in cases {
        assert_eq!(FailureReason::of_report(text), reason, "{text}");
    }
    for reason in FailureReason::ALL {
        assert_eq!(FailureReason::parse(reason.as_str()), Some(reason));
        assert_eq!(reason.to_string(), reason.as_str());
    }
    assert_eq!(FailureReason::parse("nope"), None);
}
