//! Writer, checkpoint, verification and admin use-case tests against the in-memory fakes.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use ed25519_dalek::{Signer, SigningKey};
use rustdrive_domain::{
    Event, EventKind, EventSeq, NewEvent, Permission, SubjectId, TenantId, Timestamp,
};
use uuid::Uuid;

use super::admin;
use super::chain::compute_hash;
use super::checkpoint::CheckpointPolicy;
use super::verify::{UNSIGNED_AGE_GRACE, VerifyPolicy, VerifyReport, verify_chain};
use super::writer::{AuditWriter, WRITER_LOCK, WriterSettings};
use crate::error::{AppError, ErrorCode};
use crate::fakes::{FakeAuditLog, FakeClock, FakeKms, FakeSingletonLock, FakeWorld};
use crate::ports::audit_log::AuditEntry;
use crate::ports::kms::{KeyMaterial, KmsKeyId};
use crate::ports::page::PageRequest;
use crate::ports::{AuditLog, Kms, SingletonLock};

/// A KMS that really signs with Ed25519 (the shared `FakeKms` does not), for signature
/// checks. Everything else is delegated to `FakeKms`.
#[derive(Debug)]
struct Ed25519Kms(SigningKey);

impl Ed25519Kms {
    fn new() -> Self {
        Self(SigningKey::from_bytes(&[7; 32]))
    }
}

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

/// The fake clock's start, which is also every test event's time.
const NOW: Timestamp = time::macros::datetime!(2026-12-04 12:00 UTC);

fn tenant(n: u128) -> TenantId {
    TenantId::from_uuid(Uuid::from_u128(n))
}

fn event(seq: i64, tenant: TenantId) -> Event {
    let new = NewEvent::new(tenant, EventKind::AuthzDenied, Some(SubjectId::new("eve")))
        .field("target_kind", "node")
        .field("target", format!("n-{seq}"));
    Event::stored(EventSeq(seq), NOW, new)
}

fn settings(every_entries: u64) -> WriterSettings {
    WriterSettings {
        batch: 3,
        checkpoints: CheckpointPolicy {
            every_entries,
            every: Duration::from_hours(1),
        },
        signing_key: KmsKeyId("audit-key".into()),
    }
}

/// What the writer of [`settings`] guarantees, trusting the key it signs with.
fn policy(every_entries: u64) -> VerifyPolicy {
    let s = settings(every_entries);
    VerifyPolicy::for_writer(s.checkpoints, s.batch, [s.signing_key.0])
}

/// Verifies tenant 0xA's chain from `from` at [`NOW`] under a policy that lets 1000 entries
/// go unsigned, so the tests that are not about coverage need no checkpoints.
async fn verify(log: &FakeAuditLog, kms: &dyn Kms, from: i64) -> VerifyReport {
    verify_chain(log, kms, &policy(1000), tenant(0xA), from, NOW)
        .await
        .unwrap()
}

fn writer(
    log: &Arc<FakeAuditLog>,
    lock: &FakeSingletonLock,
    kms: Arc<dyn Kms>,
    every_entries: u64,
) -> AuditWriter {
    AuditWriter::new(
        log.clone(),
        Arc::new(lock.clone()),
        kms,
        Arc::new(FakeClock::default()),
        settings(every_entries),
    )
}

/// Every tenant's entries have sequence 1..=n and link to their predecessor.
fn assert_contiguous(entries: &[AuditEntry], tenant: TenantId) -> usize {
    let mine: Vec<_> = entries.iter().filter(|e| e.tenant == tenant).collect();
    for (i, entry) in mine.iter().enumerate() {
        assert_eq!(entry.seq, i64::try_from(i).unwrap() + 1);
        if i > 0 {
            assert_eq!(entry.prev_hash, mine[i - 1].entry_hash);
        }
        assert_eq!(compute_hash(entry).unwrap(), entry.entry_hash);
    }
    mine.len()
}

async fn chained_log(events: i64, every_entries: u64, kms: Arc<dyn Kms>) -> Arc<FakeAuditLog> {
    let log = Arc::new(FakeAuditLog::default());
    for seq in 1..=events {
        log.push_event(event(seq, tenant(0xA)));
    }
    let report = writer(&log, &FakeSingletonLock::default(), kms, every_entries)
        .tick()
        .await
        .unwrap();
    assert_eq!(report.appended, usize::try_from(events).unwrap());
    log
}

#[tokio::test]
async fn writer_chains_each_tenant_separately() {
    let log = Arc::new(FakeAuditLog::default());
    for seq in 1..=8 {
        log.push_event(event(seq, tenant(if seq % 2 == 0 { 0xA } else { 0xB })));
    }
    let mut unaudited = event(9, tenant(0xA));
    unaudited.audited = false;
    log.push_event(unaudited);

    let w = writer(&log, &FakeSingletonLock::default(), Arc::new(FakeKms), 1000);
    let report = w.tick().await.unwrap();
    assert!(report.leader);
    assert_eq!(report.appended, 8);
    let entries = log.entries();
    assert_eq!(assert_contiguous(&entries, tenant(0xA)), 4);
    assert_eq!(assert_contiguous(&entries, tenant(0xB)), 4);
    assert_eq!(
        w.tick().await.unwrap().appended,
        0,
        "nothing is chained twice"
    );
}

#[tokio::test]
async fn a_late_commit_with_a_lower_sequence_is_not_skipped() {
    let log = Arc::new(FakeAuditLog::default());
    let w = writer(&log, &FakeSingletonLock::default(), Arc::new(FakeKms), 1000);
    log.push_event(event(2, tenant(0xA)));
    w.tick().await.unwrap();
    log.push_event(event(1, tenant(0xA)));
    assert_eq!(w.tick().await.unwrap().appended, 1);
    let event_seqs: Vec<_> = log.entries().iter().map(|e| e.event_seq.0).collect();
    assert_eq!(event_seqs, [2, 1]);
    assert_contiguous(&log.entries(), tenant(0xA));
}

#[tokio::test]
async fn only_the_lock_holder_writes() {
    let log = Arc::new(FakeAuditLog::default());
    log.push_event(event(1, tenant(0xA)));
    let lock = FakeSingletonLock::default();
    let held = lock.try_acquire(WRITER_LOCK).await.unwrap();
    let report = writer(&log, &lock, Arc::new(FakeKms), 1000)
        .tick()
        .await
        .unwrap();
    assert!(!report.leader);
    assert_eq!(log.entries().len(), 0);
    drop(held);
    let report = writer(&log, &lock, Arc::new(FakeKms), 1000)
        .tick()
        .await
        .unwrap();
    assert_eq!(report.appended, 1);
}

/// The worker's singleton loop holds `audit.writer` across ticks (phase 7, S2): the guard
/// stays with the holder, and another node's own tick finds the lock taken.
#[tokio::test]
async fn a_tick_under_a_held_guard_keeps_the_lock() {
    let log = Arc::new(FakeAuditLog::default());
    let lock = FakeSingletonLock::default();
    let mut guard = lock.try_acquire(WRITER_LOCK).await.unwrap().unwrap();
    let w = writer(&log, &lock, Arc::new(FakeKms), 1000);
    log.push_event(event(1, tenant(0xA)));
    assert_eq!(w.tick_held(guard.as_mut()).await.unwrap().appended, 1);
    log.push_event(event(2, tenant(0xA)));
    assert_eq!(w.tick_held(guard.as_mut()).await.unwrap().appended, 1);
    assert!(guard.still_held().await);
    assert!(
        !w.tick().await.unwrap().leader,
        "another tick finds the lock held"
    );
    assert_contiguous(&log.entries(), tenant(0xA));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_writers_keep_the_chain_contiguous() {
    let log = Arc::new(FakeAuditLog::default());
    let lock = FakeSingletonLock::default();
    let mut tasks = tokio::task::JoinSet::new();
    for node in 0..4_i64 {
        let w = writer(&log, &lock, Arc::new(FakeKms), 1000);
        let log = log.clone();
        tasks.spawn(async move {
            for i in 0..50_i64 {
                let seq = node * 1000 + i + 1;
                log.push_event(event(seq, tenant(0xA + u128::from(i % 3 == 0))));
                // A lost race with another writer is a conflict; the next tick retries.
                let _ = w.tick().await;
                tokio::task::yield_now().await;
            }
        });
    }
    while let Some(done) = tasks.join_next().await {
        done.unwrap();
    }
    let w = writer(&log, &lock, Arc::new(FakeKms), 1000);
    w.tick().await.unwrap();

    let entries = log.entries();
    assert_eq!(entries.len(), 200, "every event chained exactly once");
    let total = assert_contiguous(&entries, tenant(0xA)) + assert_contiguous(&entries, tenant(0xB));
    assert_eq!(total, 200);
}

#[tokio::test]
async fn heads_are_signed_when_due() {
    let log = chained_log(4, 3, Arc::new(FakeKms)).await;
    // Batches of 3: the head is due after the first batch, entry 4 alone is not.
    let checkpoints = log.all_checkpoints();
    assert_eq!(checkpoints.len(), 1);
    let checkpoint = &checkpoints[0];
    assert_eq!(checkpoint.seq, 3);
    assert_eq!(checkpoint.entry_hash, log.entries()[2].entry_hash);
    assert_eq!(checkpoint.kms_key_id, "audit-key");
    assert!(checkpoint.signature.starts_with(b"sig:audit-key:"));

    let quiet = chained_log(2, 3, Arc::new(FakeKms)).await;
    assert_eq!(quiet.all_checkpoints().len(), 0, "2 entries, 3 needed");
}

#[tokio::test]
async fn old_unsigned_entries_are_signed_after_the_interval() {
    let log = chained_log(1, 1000, Arc::new(FakeKms)).await;
    assert_eq!(log.all_checkpoints().len(), 0);
    let clock = Arc::new(FakeClock::default());
    clock.advance(Duration::from_hours(2));
    let w = AuditWriter::new(
        log.clone(),
        Arc::new(FakeSingletonLock::default()),
        Arc::new(FakeKms),
        clock,
        settings(1000),
    );
    assert_eq!(w.tick().await.unwrap().checkpoints, 1);
}

#[tokio::test]
async fn an_intact_chain_verifies_with_its_signatures() {
    let kms = Arc::new(Ed25519Kms::new());
    let log = chained_log(7, 3, kms.clone()).await;
    let report = verify(&log, &*kms, 1).await;
    assert!(report.ok(), "{report:?}");
    assert_eq!(report.entries_checked, 7);
    assert_eq!(report.checkpoints_checked, 2);
    assert_eq!(report.checked_through, Some(7));

    let from_four = verify(&log, &*kms, 4).await;
    assert!(from_four.ok(), "{from_four:?}");
    assert_eq!(from_four.entries_checked, 4);
}

#[tokio::test]
async fn a_tampered_entry_fails_at_its_sequence() {
    let kms = Arc::new(Ed25519Kms::new());
    let log = chained_log(7, 1000, kms.clone()).await;
    let mut edited = log.entries()[2].clone();
    edited.actor = Some(SubjectId::new("someone-else"));
    log.tamper(edited);

    let report = verify(&log, &*kms, 1).await;
    assert_eq!(report.first_failed_seq, Some(3), "{report:?}");
    assert_eq!(report.checked_through, Some(2));
    assert!(report.reason.unwrap().contains("hash"));
}

#[tokio::test]
async fn a_rehashed_entry_fails_at_the_next_link() {
    let kms = Arc::new(Ed25519Kms::new());
    let log = chained_log(5, 1000, kms.clone()).await;
    let mut edited = log.entries()[1].clone();
    edited.action = "nothing.happened".into();
    edited.entry_hash = compute_hash(&edited).unwrap();
    log.tamper(edited);

    let report = verify(&log, &*kms, 1).await;
    assert_eq!(report.first_failed_seq, Some(3), "{report:?}");
}

#[tokio::test]
async fn a_forged_signature_fails_at_the_checkpoint() {
    let kms = Arc::new(Ed25519Kms::new());
    // Signed by `FakeKms` (at seq 3), so the Ed25519 signature check must fail.
    let log = chained_log(4, 2, Arc::new(FakeKms)).await;
    let report = verify(&log, &*kms, 1).await;
    assert_eq!(report.first_failed_seq, Some(3), "{report:?}");
    assert!(report.reason.unwrap().contains("signature"));
}

#[tokio::test]
async fn a_removed_tail_is_detected_through_its_checkpoint() {
    let kms = Arc::new(Ed25519Kms::new());
    let log = chained_log(4, 4, kms.clone()).await;
    // The same chain without its last two entries, but with the checkpoint over entry 4.
    let checkpoint = log.all_checkpoints()[0].clone();
    let other = Arc::new(FakeAuditLog::default());
    for entry in log.entries().into_iter().take(2) {
        other.append(&[entry]).await.unwrap();
    }
    other.add_checkpoint(&checkpoint).await.unwrap();
    let report = verify(&other, &*kms, 1).await;
    assert_eq!(report.first_failed_seq, Some(3), "{report:?}");
}

#[tokio::test]
async fn the_writer_signs_after_every_batch_so_the_unsigned_tail_stays_bounded() {
    // Regression: the writer used to drain every pending event before signing, so a burst
    // left one checkpoint far behind the previous one.
    let log = chained_log(10, 3, Arc::new(FakeKms)).await;
    let seqs: Vec<_> = log.all_checkpoints().iter().map(|c| c.seq).collect();
    assert_eq!(seqs, [3, 6, 9]);
}

/// Tenant 0xA's chain of `entries`, rewritten from `edited` onward the way someone able to
/// disable the triggers would: edit, rehash every later entry, drop every checkpoint after it.
async fn rewritten_chain(entries: i64, edited: i64) -> (Arc<FakeAuditLog>, Arc<Ed25519Kms>) {
    let kms = Arc::new(Ed25519Kms::new());
    let log = chained_log(entries, 3, kms.clone()).await;
    let rewritten = Arc::new(FakeAuditLog::default());
    let mut prev: Option<AuditEntry> = None;
    for mut entry in log.entries() {
        if entry.seq == edited {
            entry.actor = Some(SubjectId::new("someone-else"));
        }
        if entry.seq >= edited {
            entry.prev_hash = prev.as_ref().map_or(vec![0; 32], |p| p.entry_hash.clone());
            entry.entry_hash = compute_hash(&entry).unwrap();
        }
        rewritten
            .append(std::slice::from_ref(&entry))
            .await
            .unwrap();
        prev = Some(entry);
    }
    for checkpoint in log.all_checkpoints() {
        if checkpoint.seq < edited {
            rewritten.add_checkpoint(&checkpoint).await.unwrap();
        }
    }
    (rewritten, kms)
}

#[tokio::test]
async fn a_rewrite_that_drops_the_later_checkpoints_fails_verification() {
    // Regression: verification used to check only the checkpoints that were present, so a
    // rehashed chain without them passed.
    let (log, kms) = rewritten_chain(20, 5).await;
    let report = verify_chain(&*log, &*kms, &policy(3), tenant(0xA), 1, NOW)
        .await
        .unwrap();
    assert_eq!(report.first_failed_seq, Some(4), "{report:?}");
    assert!(report.reason.unwrap().contains("no signed checkpoint"));
    assert_eq!(
        report.checkpoints_checked, 1,
        "the checkpoint at 3 is intact"
    );
}

#[tokio::test]
async fn an_unsigned_tail_within_the_bound_passes() {
    // Six entries after the last checkpoint: what a writer with batches of 3 may leave.
    let (log, kms) = rewritten_chain(9, 4).await;
    let report = verify_chain(&*log, &*kms, &policy(3), tenant(0xA), 1, NOW)
        .await
        .unwrap();
    assert!(report.ok(), "{report:?}");
}

#[tokio::test]
async fn an_old_entry_without_a_checkpoint_fails_at_its_seq() {
    let kms = Arc::new(Ed25519Kms::new());
    let log = chained_log(5, 3, kms.clone()).await;
    // Checkpoint at 3; entries 4 and 5 are unsigned, written at `NOW`.
    let limit = Duration::from_hours(1) + UNSIGNED_AGE_GRACE;
    let in_time = NOW + limit;
    let report = verify_chain(&*log, &*kms, &policy(3), tenant(0xA), 1, in_time)
        .await
        .unwrap();
    assert!(report.ok(), "{report:?}");

    let late = in_time + Duration::from_secs(1);
    let report = verify_chain(&*log, &*kms, &policy(3), tenant(0xA), 1, late)
        .await
        .unwrap();
    assert_eq!(report.first_failed_seq, Some(4), "{report:?}");
    assert!(report.reason.unwrap().contains("older than"));
}

#[tokio::test]
async fn a_checkpoint_signed_by_an_untrusted_key_fails() {
    let kms = Arc::new(Ed25519Kms::new());
    let log = chained_log(4, 3, kms.clone()).await;
    let mut policy = policy(3);
    policy.signing_keys = ["another-key".to_owned()].into();
    let report = verify_chain(&*log, &*kms, &policy, tenant(0xA), 1, NOW)
        .await
        .unwrap();
    assert_eq!(report.first_failed_seq, Some(3), "{report:?}");
    assert!(
        report
            .reason
            .unwrap()
            .contains("not an accepted signing key")
    );
}

#[tokio::test]
async fn verifying_from_mid_chain_counts_the_checkpoint_before_it() {
    let kms = Arc::new(Ed25519Kms::new());
    let log = chained_log(10, 3, kms.clone()).await;
    // Checkpoints at 3, 6 and 9; from 8 only the one at 9 is checked, 6 counts as coverage.
    let report = verify_chain(&*log, &*kms, &policy(3), tenant(0xA), 8, NOW)
        .await
        .unwrap();
    assert!(report.ok(), "{report:?}");
    assert_eq!(report.checkpoints_checked, 1);
}

#[tokio::test]
async fn admin_use_cases_need_the_audit_permission() {
    let world = FakeWorld::new();
    let member = world.ctx("alice");
    let page = PageRequest::first(10);
    let err = admin::list(&world.services, &member, 1, &page)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    let err = admin::verify(&world.services, &member, 1)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    let err = admin::export(&world.services, &member, 1)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);

    let denials = world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials.len(), 3);
    assert!(denials.iter().all(|e| e.audited));
    assert_eq!(denials[0].payload["target"], "drive.admin.audit");
    assert_eq!(denials[0].payload["needed"], "drive.admin.audit");
    assert_eq!(denials[0].payload["outcome"], "denied");
}

#[tokio::test]
async fn admins_list_export_and_verify_their_tenant() {
    let world = FakeWorld::new();
    for seq in 1..=5 {
        world.audit.push_event(event(seq, world.tenant()));
    }
    world.audit.push_event(event(6, world.other_tenant()));
    let w = AuditWriter::new(
        world.audit.clone(),
        Arc::new(FakeSingletonLock::default()),
        world.kms.clone(),
        world.clock.clone(),
        settings(1000),
    );
    w.tick().await.unwrap();
    let admin = world.admin_ctx("root");

    let page = admin::list(&world.services, &admin, 2, &PageRequest::first(3))
        .await
        .unwrap();
    let seqs: Vec<_> = page.items.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, [2, 3, 4]);
    assert!(page.next.is_some());

    let mut export = admin::export(&world.services, &admin, 1).await.unwrap();
    let mut exported = Vec::new();
    while let Some(items) = export.next_page().await.unwrap() {
        exported.extend(items);
    }
    assert_eq!(exported.len(), 5, "only the caller's tenant");

    let report = admin::verify(&world.services, &admin, 1).await.unwrap();
    assert!(report.ok());
    assert_eq!(report.entries_checked, 5);
    let verified = world.uow.events_of(EventKind::AuditVerified).await;
    assert_eq!(verified.len(), 1);
    assert!(verified[0].audited);
    assert_eq!(world.uow.events_of(EventKind::AuditExported).await.len(), 1);
}

/// Retention R6: who may read the audit log but no holds sees that an entry is there, and that
/// the chain is intact, not what it says.
#[tokio::test]
async fn hold_entries_are_restricted_without_the_hold_permission() {
    let world = FakeWorld::new();
    let kinds = [
        EventKind::TrashEmptied,
        EventKind::LegalHoldPlaced,
        EventKind::LegalHoldChanged,
        EventKind::LegalHoldReleased,
    ];
    for (seq, kind) in (1..).zip(kinds) {
        let actor = Some(SubjectId::new("counsel"));
        let new = NewEvent::new(world.tenant(), kind, actor).field("name", "Case 7");
        let stored = Event::stored(EventSeq(seq), NOW, new);
        world.audit.push_event(stored);
    }
    let w = AuditWriter::new(
        world.audit.clone(),
        Arc::new(FakeSingletonLock::default()),
        world.kms.clone(),
        world.clock.clone(),
        settings(1000),
    );
    w.tick().await.unwrap();
    let counsel = world.admin_ctx("counsel");
    let mut auditor = world.admin_ctx("root");
    auditor.permissions.remove(&Permission::AdminLegalHold);
    let page = PageRequest::first(10);
    let s = &world.services;

    let full = admin::list(s, &counsel, 1, &page).await.unwrap().items;
    let seen = admin::list(s, &auditor, 1, &page).await.unwrap().items;
    let mut export = admin::export(s, &auditor, 1).await.unwrap();
    assert_eq!(export.next_page().await.unwrap().unwrap(), seen);

    assert_eq!(full[1].action, "legal_hold.placed");
    assert_eq!(full[1].payload["name"], "Case 7");
    assert_eq!(seen[0], full[0], "other entries are whole");
    for (entry, whole) in seen.iter().zip(&full).skip(1) {
        assert_eq!(entry.action, admin::RESTRICTED);
        assert_eq!((&entry.actor, &entry.target), (&None, &None));
        assert_eq!(entry.payload.len(), 0);
        assert_eq!((entry.seq, entry.at), (whole.seq, whole.at));
        assert_eq!(entry.prev_hash, whole.prev_hash);
        assert_eq!(entry.entry_hash, whole.entry_hash);
    }
    assert!(admin::verify(s, &auditor, 1).await.unwrap().ok());
}
