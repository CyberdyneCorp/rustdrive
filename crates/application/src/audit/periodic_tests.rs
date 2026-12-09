//! `audit.verify` against the in-memory fakes: incremental runs, full sweeps, persisted and
//! forged positions, failure counting and the `audit.verify_failed` event.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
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
use crate::ports::audit_log::{AuditEntry, ChainHead, PendingEvent, UnsignedHead};
use crate::ports::kms::{KeyMaterial, KmsKeyId};
use crate::ports::page::Page;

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

/// The chain as an attacker or a failing database presents it: entries and checkpoints are
/// passed through `entry` and `checkpoint` (`None` drops one), reads of `unavailable` fail,
/// and `inject` is added to the checkpoints once the first entries are read (a checkpoint
/// committed while a run is in progress).
struct ScriptedLog {
    inner: Arc<FakeAuditLog>,
    entry: Rewrite<AuditEntry>,
    checkpoint: Rewrite<Checkpoint>,
    unavailable: Option<TenantId>,
    inject: Mutex<Option<Checkpoint>>,
}

type Rewrite<T> = Box<dyn Fn(T) -> Option<T> + Send + Sync>;

impl fmt::Debug for ScriptedLog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScriptedLog").finish_non_exhaustive()
    }
}

impl ScriptedLog {
    fn new(inner: Arc<FakeAuditLog>) -> Self {
        Self {
            inner,
            entry: Box::new(Some),
            checkpoint: Box::new(Some),
            unavailable: None,
            inject: Mutex::default(),
        }
    }

    fn reachable(&self, tenant: TenantId) -> Result<(), AppError> {
        if self.unavailable == Some(tenant) {
            return Err(AppError::unavailable("audit log unreachable"));
        }
        Ok(())
    }
}

#[async_trait]
impl AuditLog for ScriptedLog {
    async fn pending_events(&self, limit: u16) -> Result<Vec<PendingEvent>, AppError> {
        self.inner.pending_events(limit).await
    }

    async fn head(&self, tenant: TenantId) -> Result<Option<ChainHead>, AppError> {
        self.inner.head(tenant).await
    }

    async fn append(&self, entries: &[AuditEntry]) -> Result<(), AppError> {
        self.inner.append(entries).await
    }

    async fn entries(
        &self,
        tenant: TenantId,
        from: i64,
        page: &PageRequest,
    ) -> Result<Page<AuditEntry>, AppError> {
        self.reachable(tenant)?;
        let found = AuditLog::entries(&*self.inner, tenant, from, page).await?;
        let injected = self.inject.lock().unwrap().take();
        if let Some(checkpoint) = injected {
            self.inner.add_checkpoint(&checkpoint).await?;
        }
        Ok(Page {
            items: found.items.into_iter().filter_map(&self.entry).collect(),
            next: found.next,
        })
    }

    async fn add_checkpoint(&self, checkpoint: &Checkpoint) -> Result<(), AppError> {
        self.inner.add_checkpoint(checkpoint).await
    }

    async fn unsigned_heads(&self) -> Result<Vec<UnsignedHead>, AppError> {
        self.inner.unsigned_heads().await
    }

    async fn checkpoints(&self, tenant: TenantId, from: i64) -> Result<Vec<Checkpoint>, AppError> {
        self.reachable(tenant)?;
        let found = self.inner.checkpoints(tenant, from).await?;
        Ok(found.into_iter().filter_map(&self.checkpoint).collect())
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
struct CountedFailures {
    failed: Mutex<Vec<FailureReason>>,
    unverified: Mutex<Vec<TenantId>>,
}

impl CountedFailures {
    fn seen(&self) -> Vec<FailureReason> {
        self.failed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn unverified(&self) -> Vec<TenantId> {
        self.unverified
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl VerifyFailures for CountedFailures {
    fn failed(&self, _tenant: TenantId, broken: &Broken) {
        let mut failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner);
        failed.push(broken.reason);
    }

    fn unverified(&self, tenant: TenantId, _error: &AppError) {
        let mut unverified = self
            .unverified
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        unverified.push(tenant);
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
    /// The singleton of one long-running process, made on the first [`Harness::tick`].
    task: OnceLock<PeriodicVerify>,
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
            task: OnceLock::new(),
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
        self.verifier_over(self.log.clone())
    }

    /// A fresh singleton reading the chain through `audit`.
    fn verifier_over(&self, audit: Arc<dyn AuditLog>) -> PeriodicVerify {
        PeriodicVerify::new(PeriodicVerifyPorts {
            audit,
            kms: self.kms.clone(),
            uow: self.uow.clone(),
            progress: self.progress.clone(),
            failures: self.failures.clone(),
            clock: self.clock.clone(),
            policy: Self::policy(),
        })
    }

    /// One tick of the long-running singleton: its first is a full sweep, later ones within
    /// a day are incremental.
    async fn tick(&self) {
        let task = self.task.get_or_init(|| self.verifier());
        task.tick(&mut LostAfter(usize::MAX)).await.unwrap();
    }

    fn progress(&self, tenant: TenantId) -> VerifyProgress {
        self.progress.of(tenant).expect("progress recorded")
    }

    fn entry(&self, tenant: TenantId, seq: i64) -> AuditEntry {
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

    /// Edits entry `seq`'s action and rehashes it, as someone able to disable the triggers
    /// would; returns the new hash.
    fn rehash(&self, tenant: TenantId, seq: i64) -> Vec<u8> {
        let mut entry = self.entry(tenant, seq);
        entry.action = "file.created".into();
        entry.entry_hash = compute_hash(&entry).unwrap();
        let hash = entry.entry_hash.clone();
        self.log.tamper(entry);
        hash
    }

    fn signed_seqs(&self, tenant: TenantId) -> Vec<i64> {
        let checkpoints = self.log.all_checkpoints().into_iter();
        checkpoints
            .filter(|c| c.tenant == tenant)
            .map(|c| c.seq)
            .collect()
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

fn failed(seq: i64, reason: FailureReason) -> VerifyStatus {
    VerifyStatus::Failed { seq, reason }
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

    // A run with nothing new keeps the position.
    h.tick().await;
    assert_eq!(h.progress(a).verified_seq, signed);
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
async fn runs_continue_from_the_position_and_the_daily_full_sweep_rereads_the_chain() {
    let a = tenant(0xA);
    let h = Harness::new(&[a]);
    h.chain(a, 10).await;
    h.tick().await;
    let first = h.progress(a);
    assert!(first.verified_seq > 2);

    // An incremental run does not read entries before the position again.
    h.edit(a, 2);
    h.chain(a, 6).await;
    h.clock.advance(Duration::from_hours(23));
    h.tick().await;
    let second = h.progress(a);
    assert_eq!(second.status, VerifyStatus::Ok);
    assert!(second.verified_seq > first.verified_seq, "{second:?}");

    // A day after the last full sweep, the next run starts at sequence 1 again.
    h.clock.advance(Duration::from_hours(1));
    h.tick().await;
    assert_eq!(h.progress(a).status, failed(2, FailureReason::Hash));
    assert_eq!(h.failures.seen(), [FailureReason::Hash]);
    assert_eq!(h.failed_events().await.len(), 1);
}

#[tokio::test]
async fn a_new_holder_starts_with_a_full_sweep_and_then_resumes_from_the_position() {
    let a = tenant(0xA);
    let h = Harness::new(&[a]);
    h.chain(a, 10).await;
    h.tick().await;
    let position = h.progress(a).verified_seq;

    // A restart (or a leader change) reads the whole chain once ...
    h.edit(a, 2);
    let restarted = h.verifier();
    restarted.tick(&mut LostAfter(usize::MAX)).await.unwrap();
    assert_eq!(h.progress(a).status, failed(2, FailureReason::Hash));

    // ... and the next new holder, finding no new failure, resumes from the recorded
    // position: an edit before it is left to the next full sweep.
    let b = tenant(0xB);
    let h = Harness::new(&[b]);
    h.chain(b, 10).await;
    let restarted = h.verifier();
    restarted.tick(&mut LostAfter(usize::MAX)).await.unwrap();
    assert_eq!(h.progress(b).verified_seq, position);
    h.edit(b, 2);
    h.chain(b, 6).await;
    restarted.tick(&mut LostAfter(usize::MAX)).await.unwrap();
    assert_eq!(h.progress(b).status, VerifyStatus::Ok);
    assert!(h.progress(b).verified_seq > position);
}

#[tokio::test]
async fn an_edited_entry_counts_a_hash_failure_and_writes_one_event() {
    let a = tenant(0xA);
    let h = Harness::new(&[a]);
    h.chain(a, 6).await;
    h.edit(a, 3);
    h.tick().await;

    let p = h.progress(a);
    assert_eq!(p.status, failed(3, FailureReason::Hash));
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
    assert_eq!(h.progress(a).status, failed(3, FailureReason::Hash));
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
    h.rehash(a, position);
    h.tick().await;
    assert_eq!(h.progress(a).status, failed(position, FailureReason::Hash));
    assert_eq!(h.failures.seen(), [FailureReason::Hash]);
    assert_eq!(h.failed_events().await.len(), 1);
}

#[tokio::test]
async fn a_position_moved_to_a_rewritten_entry_fails_on_its_checkpoint() {
    let a = tenant(0xA);
    let h = Harness::new(&[a]);
    h.chain(a, 10).await;
    h.tick().await;
    let position = h.progress(a).verified_seq;

    // Someone with write access rewrites the verified entry and records its new hash as the
    // position, so the hash comparison passes; the checkpoint still signs the old hash.
    let forged = h.rehash(a, position);
    let mut progress = h.progress(a);
    progress.verified_hash = Some(forged);
    h.progress.save(&progress).await.unwrap();
    h.tick().await;
    assert_eq!(
        h.progress(a).status,
        failed(position, FailureReason::Checkpoint)
    );
    assert_eq!(h.failures.seen(), [FailureReason::Checkpoint]);
}

#[tokio::test]
async fn a_position_moved_to_an_unsigned_entry_fails() {
    let a = tenant(0xA);
    let h = Harness::new(&[a]);
    h.chain(a, 10).await;
    h.tick().await;
    let signed = h.signed_seqs(a);
    let unsigned = (1..=10).rev().find(|s| !signed.contains(s)).unwrap();

    let mut progress = h.progress(a);
    progress.verified_seq = unsigned;
    progress.verified_hash = Some(h.entry(a, unsigned).entry_hash);
    h.progress.save(&progress).await.unwrap();
    h.tick().await;
    assert_eq!(
        h.progress(a).status,
        failed(unsigned, FailureReason::Checkpoint)
    );
}

#[tokio::test]
async fn a_position_backed_by_a_forged_checkpoint_fails_its_signature() {
    let a = tenant(0xA);
    let h = Harness::new(&[a]);
    h.chain(a, 10).await;
    h.tick().await;
    let position = h.progress(a).verified_seq;

    // The attacker also rewrites the checkpoint to the new hash, but cannot sign it.
    let forged = h.rehash(a, position);
    let mut progress = h.progress(a);
    progress.verified_hash = Some(forged.clone());
    h.progress.save(&progress).await.unwrap();
    let mut log = ScriptedLog::new(h.log.clone());
    log.checkpoint = Box::new(move |mut c| {
        if c.seq == position {
            c.entry_hash.clone_from(&forged);
            c.signature = vec![0; 64];
        }
        Some(c)
    });
    let task = h.verifier_over(Arc::new(log));
    task.tick(&mut LostAfter(usize::MAX)).await.unwrap();
    assert_eq!(
        h.progress(a).status,
        failed(position, FailureReason::Checkpoint)
    );
    assert_eq!(h.failures.seen(), [FailureReason::Checkpoint]);
}

#[tokio::test]
async fn a_checkpoint_committed_during_a_run_is_verified_before_it_becomes_the_position() {
    let a = tenant(0xA);
    let h = Harness::new(&[a]);
    h.chain(a, 6).await;
    h.chain(a, 2).await;
    let head = h.entry(a, 8);
    assert!(!h.signed_seqs(a).contains(&8), "the head is unsigned");

    // A checkpoint with a bad signature appears after the run read its checkpoints.
    let log = ScriptedLog::new(h.log.clone());
    *log.inject.lock().unwrap() = Some(Checkpoint {
        tenant: a,
        seq: 8,
        entry_hash: head.entry_hash.clone(),
        signature: vec![0; 64],
        kms_key_id: KEY.into(),
        at: h.clock.now(),
    });
    let task = h.verifier_over(Arc::new(log));
    task.tick(&mut LostAfter(usize::MAX)).await.unwrap();
    let p = h.progress(a);
    assert_eq!(p.status, VerifyStatus::Ok);
    assert!(
        p.verified_seq < 8,
        "an unverified checkpoint is not the position: {p:?}"
    );

    // The next run starts at or before it and checks its signature.
    task.tick(&mut LostAfter(usize::MAX)).await.unwrap();
    assert_eq!(h.progress(a).status, failed(8, FailureReason::Checkpoint));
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
    assert_eq!(h.progress(a).status, failed(5, FailureReason::Link));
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
async fn a_tenant_that_cannot_be_read_does_not_stop_the_others() {
    let (a, b) = (tenant(0xA), tenant(0xB));
    let h = Harness::new(&[a, b]);
    h.chain(a, 4).await;
    h.chain(b, 6).await;
    h.edit(b, 2);
    let mut log = ScriptedLog::new(h.log.clone());
    log.unavailable = Some(a);
    let task = h.verifier_over(Arc::new(log));

    let ticked = task.tick(&mut LostAfter(usize::MAX)).await;
    assert!(ticked.is_err(), "the tick still reports the error");
    assert_eq!(h.failures.unverified(), [a]);
    assert_eq!(
        h.progress.of(a),
        None,
        "nothing recorded for the unread tenant"
    );
    assert_eq!(h.progress(b).status, failed(2, FailureReason::Hash));
    assert_eq!(h.failures.seen(), [FailureReason::Hash]);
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
    assert_eq!(FULL_SWEEP_INTERVAL, Duration::from_hours(24));
}

/// The reason the real verifier gives for `a`'s chain read through `log`.
async fn reason_of(
    h: &Harness,
    log: ScriptedLog,
    policy: &VerifyPolicy,
) -> (String, FailureReason) {
    let a = tenant(0xA);
    let report = verify_chain(&log, &*h.kms, policy, a, 1, h.clock.now());
    let text = report.await.unwrap().reason.expect("the chain fails");
    let reason = FailureReason::of_report(&text);
    (text, reason)
}

/// How the chain is presented to the verifier, and the reason its failure maps to.
type Case = (
    fn(AuditEntry) -> Option<AuditEntry>,
    fn(Checkpoint) -> Option<Checkpoint>,
    FailureReason,
);

#[tokio::test]
async fn failure_reasons_classify_every_verifier_message() {
    let a = tenant(0xA);
    let h = Harness::new(&[a]);
    h.chain(a, 10).await;
    let signed = h.signed_seqs(a);
    assert!(
        signed.iter().any(|s| *s > 3),
        "a checkpoint after entry 3: {signed:?}"
    );
    let policy = Harness::policy();
    let cases: [Case; 8] = [
        (|e| (e.seq != 3).then_some(e), Some, FailureReason::Missing),
        (|e| (e.seq <= 2).then_some(e), Some, FailureReason::Missing),
        (
            |mut e| {
                if e.seq == 3 {
                    e.tenant = tenant(0xF);
                }
                Some(e)
            },
            Some,
            FailureReason::Other,
        ),
        (
            |mut e| {
                if e.seq == 3 {
                    e.prev_hash = vec![9; 32];
                    e.entry_hash = compute_hash(&e).unwrap();
                }
                Some(e)
            },
            Some,
            FailureReason::Link,
        ),
        (
            |mut e| {
                if e.seq == 3 {
                    e.action = "file.created".into();
                }
                Some(e)
            },
            Some,
            FailureReason::Hash,
        ),
        (
            Some,
            |mut c| {
                c.entry_hash = vec![1; 32];
                Some(c)
            },
            FailureReason::Checkpoint,
        ),
        (
            Some,
            |mut c| {
                c.kms_key_id = "other-key".into();
                Some(c)
            },
            FailureReason::Checkpoint,
        ),
        (
            Some,
            |mut c| {
                c.signature = vec![0; 64];
                Some(c)
            },
            FailureReason::Checkpoint,
        ),
    ];
    for (entry, checkpoint, expected) in cases {
        let mut log = ScriptedLog::new(h.log.clone());
        log.entry = Box::new(entry);
        log.checkpoint = Box::new(checkpoint);
        let (text, reason) = reason_of(&h, log, &policy).await;
        assert_eq!(reason, expected, "{text}");
    }

    // Coverage, by count and by age: an unsigned chain.
    let h = Harness::new(&[a]);
    h.chain(a, 2).await;
    let strict = VerifyPolicy {
        max_unsigned_entries: 1,
        ..Harness::policy()
    };
    let by_count = reason_of(&h, ScriptedLog::new(h.log.clone()), &strict).await;
    assert_eq!(by_count.1, FailureReason::Coverage, "{}", by_count.0);
    h.clock.advance(Duration::from_hours(2));
    let by_age = reason_of(&h, ScriptedLog::new(h.log.clone()), &policy).await;
    assert_eq!(by_age.1, FailureReason::Coverage, "{}", by_age.0);
    assert_ne!(by_count.0, by_age.0, "two different messages");
}

#[test]
fn failure_reason_labels_round_trip() {
    for reason in FailureReason::ALL {
        assert_eq!(FailureReason::parse(reason.as_str()), Some(reason));
        assert_eq!(reason.to_string(), reason.as_str());
    }
    assert_eq!(FailureReason::parse("nope"), None);
}

/// A replica that has replayed the chain up to entry `through`: later entries and their
/// checkpoints are not there yet.
fn lagging(h: &Harness, through: i64) -> ScriptedLog {
    let mut log = ScriptedLog::new(h.log.clone());
    log.entry = Box::new(move |e| (e.seq <= through).then_some(e));
    log.checkpoint = Box::new(move |c| (c.seq <= through).then_some(c));
    log
}

/// A fresh singleton reading the chain from `replica` first (task 1.9).
fn on_replica(h: &Harness, replica: ScriptedLog) -> PeriodicVerify {
    h.verifier().reading_from(Arc::new(replica))
}

#[tokio::test]
async fn a_replica_behind_the_position_is_checked_on_the_primary_and_raises_nothing() {
    let a = tenant(0xA);
    let h = Harness::new(&[a]);
    h.chain(a, 12).await;
    h.tick().await;
    let position = h.progress(a).verified_seq;
    assert!(position > 3, "{position}");

    // The replica has not replayed the verified entry yet: on it, that entry is missing.
    let task = on_replica(&h, lagging(&h, 3));
    task.tick(&mut LostAfter(usize::MAX)).await.unwrap();
    assert_eq!(h.progress(a).status, VerifyStatus::Ok);
    assert_eq!(
        h.progress(a).verified_seq,
        position,
        "the primary's verdict"
    );
    assert_eq!(h.failures.seen(), []);
    assert_eq!(h.failed_events().await.len(), 0);
}

#[tokio::test]
async fn a_passing_replica_run_records_the_prefix_it_verified() {
    let a = tenant(0xA);
    let h = Harness::new(&[a]);
    h.chain(a, 12).await;
    let task = on_replica(&h, lagging(&h, 9));
    task.tick(&mut LostAfter(usize::MAX)).await.unwrap();
    let p = h.progress(a);
    assert_eq!(p.status, VerifyStatus::Ok);
    let signed = h.signed_seqs(a).into_iter().filter(|s| *s <= 9).max();
    assert_eq!(
        p.verified_seq,
        signed.unwrap(),
        "the newest checkpoint on the replica"
    );

    // Once caught up, the next run moves on from there.
    let caught_up = on_replica(&h, lagging(&h, i64::MAX));
    caught_up.tick(&mut LostAfter(usize::MAX)).await.unwrap();
    assert_eq!(h.progress(a).status, VerifyStatus::Ok);
    assert!(h.progress(a).verified_seq >= p.verified_seq);
}

#[tokio::test]
async fn a_broken_chain_fails_once_the_primary_confirms_it() {
    let a = tenant(0xA);
    let h = Harness::new(&[a]);
    h.chain(a, 8).await;
    h.edit(a, 3);
    let task = on_replica(&h, lagging(&h, i64::MAX));
    task.tick(&mut LostAfter(usize::MAX)).await.unwrap();
    assert_eq!(h.progress(a).status, failed(3, FailureReason::Hash));
    assert_eq!(h.failures.seen(), [FailureReason::Hash], "counted once");
    assert_eq!(h.failed_events().await.len(), 1);
}

#[tokio::test]
async fn an_unreadable_replica_falls_back_to_the_primary() {
    let a = tenant(0xA);
    let h = Harness::new(&[a]);
    h.chain(a, 8).await;
    let mut replica = ScriptedLog::new(h.log.clone());
    replica.unavailable = Some(a);
    let task = on_replica(&h, replica);
    task.tick(&mut LostAfter(usize::MAX)).await.unwrap();
    assert_eq!(h.progress(a).status, VerifyStatus::Ok);
    assert_eq!(h.failures.unverified(), []);
}
