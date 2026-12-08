//! Anchoring against the fakes: the setting, the scan, the job and the verify step.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use rustdrive_domain::{
    AnchorState, AuditAnchor, EventKind, LedgerKind, Permission, Role, TenantId, Winston,
};

use super::verify::{anchor_step, verify};
use super::{ANCHOR_KIND, AnchorJob, AnchorPorts, AnchorScan, AnchorSettings, SCAN_NAME, settings};
use crate::audit::anchors::AnchorStatus;
use crate::error::ErrorCode;
use crate::fakes::{FakeSingletonLock, FakeWorld};
use crate::jobs::{
    Backoff, Finished, JobHandler, JobRegistry, JobRunner, SingletonTask, WorkerSettings,
};
use crate::ports::audit_log::Checkpoint;
use crate::ports::job_queue::{Job, JobState};
use crate::ports::page::PageRequest;
use crate::ports::{AuditLog, Clock, SingletonLock};
use crate::uow::UnitOfWork;

const HOUR: Duration = Duration::from_hours(1);
const MINUTE: Duration = Duration::from_mins(1);

struct Fixture {
    world: FakeWorld,
    ports: AnchorPorts,
    runner: JobRunner,
}

fn fixture() -> Fixture {
    let world = FakeWorld::new();
    let ports = AnchorPorts {
        uow: world.uow.clone(),
        audit: world.audit.clone(),
        arweave: Some(world.arweave.clone()),
        clock: world.clock.clone(),
        ids: world.ids.clone(),
        settings: AnchorSettings {
            confirmations: 1,
            ..AnchorSettings::default()
        },
    };
    let mut registry = JobRegistry::new();
    registry
        .register(Arc::new(AnchorJob::new(ports.clone())), 1)
        .unwrap();
    let runner = JobRunner::new(
        world.uow.clone(),
        world.clock.clone(),
        Arc::new(registry),
        WorkerSettings {
            worker_id: "w".into(),
            lease: Duration::from_secs(30),
            backoff: Backoff::default(),
        },
    );
    Fixture {
        world,
        ports,
        runner,
    }
}

impl Fixture {
    fn tenant(&self) -> TenantId {
        self.world.tenant()
    }

    /// Turns anchoring on (60-minute interval) as a tenant admin.
    async fn enable(&self) {
        let admin = self.world.admin_ctx("root");
        settings::put(&self.world.services, &admin, true, 60)
            .await
            .unwrap();
    }

    /// Signs checkpoint `seq` now: in the audit log and as the newest checkpoint.
    async fn sign(&self, seq: i64) -> Checkpoint {
        let byte = u8::try_from(seq).unwrap();
        let checkpoint = Checkpoint {
            tenant: self.tenant(),
            seq,
            entry_hash: vec![byte; 32],
            signature: vec![byte; 64],
            kms_key_id: "rustdrive-audit".into(),
            at: self.world.clock.now(),
        };
        self.world.audit.add_checkpoint(&checkpoint).await.unwrap();
        let state = self.world.uow.shared_state();
        let mut state = state.lock().await;
        let newest = &mut state.audit_anchors.newest_checkpoints;
        newest.insert(self.tenant(), seq);
        checkpoint
    }

    async fn grant(&self, winston: u64) {
        let state = self.world.uow.shared_state();
        let mut state = state.lock().await;
        state
            .credits
            .balances
            .insert(self.tenant(), Winston::new(winston));
    }

    async fn balance(&self) -> Winston {
        let state = self.world.uow.state().await;
        state
            .credits
            .balances
            .get(&self.tenant())
            .copied()
            .unwrap_or_default()
    }

    async fn ledger(&self) -> Vec<LedgerKind> {
        let state = self.world.uow.state().await;
        state.credits.ledger.iter().map(|e| e.kind).collect()
    }

    async fn scan(&self) {
        let scan = AnchorScan::new(self.ports.clone());
        let lock = FakeSingletonLock::default();
        let mut guard = lock.try_acquire(SCAN_NAME).await.unwrap().unwrap();
        scan.tick(guard.as_mut()).await.unwrap();
    }

    /// Runs every due job; returns how many ran.
    async fn run_due(&self) -> usize {
        let mut ran = 0;
        while let Some(job) = self.runner.claim().await.unwrap() {
            let finished = self.runner.run_claimed(&job).await.unwrap();
            assert_eq!(finished, Finished::Succeeded, "{job:?}");
            ran += 1;
        }
        ran
    }

    async fn queued(&self) -> Vec<Job> {
        let state = self.world.uow.state().await;
        let jobs = state.jobs.jobs.values();
        let queued = jobs.filter(|j| j.kind == ANCHOR_KIND && j.state == JobState::Queued);
        queued.cloned().collect()
    }

    async fn anchor(&self, seq: i64) -> Option<AuditAnchor> {
        let state = self.world.uow.state().await;
        state
            .audit_anchors
            .anchors
            .get(&(self.tenant(), seq))
            .cloned()
    }

    async fn anchors(&self) -> Vec<(i64, AnchorState)> {
        let state = self.world.uow.state().await;
        let anchors = state.audit_anchors.anchors.values();
        anchors.map(|a| (a.checkpoint_seq, a.state)).collect()
    }

    /// Confirms every submission so far on the fake gateway.
    fn mine(&self) {
        for submission in self.world.arweave.submissions() {
            self.world.arweave.confirm(&submission, 1);
        }
    }
}

// Task 4.1: the setting.

#[tokio::test]
async fn an_admin_changes_the_setting_and_the_change_is_audited() {
    let f = fixture();
    let admin = f.world.admin_ctx("root");
    let stored = settings::put(&f.world.services, &admin, true, 30)
        .await
        .unwrap();
    assert!(stored.enabled);
    assert_eq!(stored.interval_minutes, 30);
    let view = settings::get(&f.world.services, &admin, &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(view.settings, stored);
    assert_eq!(view.anchors.items.len(), 0);

    let events = f
        .world
        .uow
        .events_of(EventKind::AuditAnchoringUpdated)
        .await;
    assert_eq!(events.len(), 1);
    assert!(events[0].audited);
    assert_eq!(events[0].actor.as_ref().unwrap().as_str(), "root");
    assert_eq!(events[0].payload["enabled"]["old"], false);
    assert_eq!(events[0].payload["enabled"]["new"], true);
    assert_eq!(events[0].payload["interval_minutes"]["new"], 30);
}

#[tokio::test]
async fn without_the_audit_permission_or_the_admin_role_nothing_changes() {
    let f = fixture();
    let member = f.world.ctx("bob");
    let mut no_role = f.world.admin_ctx("dave");
    no_role.roles = BTreeSet::from([Role::Member]);
    let mut no_permission = f.world.admin_ctx("erin");
    no_permission.permissions.remove(&Permission::AdminAudit);
    for ctx in [member, no_role, no_permission] {
        let err = settings::put(&f.world.services, &ctx, true, 60)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden, "{}", ctx.subject.as_str());
        let err = settings::get(&f.world.services, &ctx, &PageRequest::first(10))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);
    }
    let state = f.world.uow.state().await;
    assert!(state.anchoring_settings.settings.is_empty());
    let updates = f.world.uow.events_of(EventKind::AuditAnchoringUpdated);
    assert_eq!(updates.await.len(), 0);
    assert_eq!(f.world.uow.events_of(EventKind::AuthzDenied).await.len(), 6);
}

#[tokio::test]
async fn an_interval_out_of_bounds_is_refused() {
    let f = fixture();
    let admin = f.world.admin_ctx("root");
    for minutes in [14, 7 * 24 * 60 + 1] {
        let err = settings::put(&f.world.services, &admin, true, minutes)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest, "{minutes}");
    }
    assert!(
        f.world
            .uow
            .state()
            .await
            .anchoring_settings
            .settings
            .is_empty()
    );
}

// Task 4.2: the scan and the job.

#[tokio::test]
async fn the_scan_queues_one_anchor_of_the_newest_checkpoint() {
    let f = fixture();
    f.sign(2).await;
    f.scan().await;
    assert!(f.queued().await.is_empty(), "anchoring is off");

    f.enable().await;
    f.sign(4).await;
    f.scan().await;
    f.scan().await;
    let queued = f.queued().await;
    assert_eq!(queued.len(), 1, "one job per checkpoint");
    assert_eq!(queued[0].payload["seq"], 4);
    assert_eq!(f.anchors().await, [(4, AnchorState::Pending)]);
}

#[tokio::test]
async fn nothing_is_queued_while_arweave_is_off() {
    let mut f = fixture();
    f.ports.arweave = None;
    f.enable().await;
    f.sign(1).await;
    f.scan().await;
    assert_eq!(f.queued().await.len(), 0);
    assert_eq!(f.anchors().await, Vec::new());
}

#[tokio::test]
async fn an_anchor_is_uploaded_confirmed_and_settled() {
    let f = fixture();
    f.enable().await;
    f.grant(10_000).await;
    let checkpoint = f.sign(3).await;
    f.scan().await;
    assert_eq!(f.run_due().await, 1);

    let items = f.world.arweave.items();
    assert_eq!(items.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&items[0].data).unwrap();
    assert_eq!(body["headHash"], "03".repeat(32));
    assert_eq!(body["signature"], "03".repeat(64));
    assert_eq!(body["seq"], checkpoint.seq);
    for absent in ["actor", "target", "payload", "action"] {
        assert!(body.get(absent).is_none(), "{absent}");
    }
    let submitted = f.anchor(3).await.unwrap();
    assert_eq!(submitted.state, AnchorState::Submitted);
    assert_eq!(submitted.item_id.as_ref(), Some(&items[0].id));
    let cost = submitted.cost;
    assert!(cost > Winston::ZERO);
    assert_eq!(f.balance().await, Winston::new(10_000 - cost.get()));

    // Not mined yet: the poll waits and queues the next one.
    f.world.clock.advance(MINUTE);
    assert_eq!(f.run_due().await, 1);
    assert_eq!(f.anchor(3).await.unwrap().state, AnchorState::Submitted);

    f.mine();
    f.world.clock.advance(MINUTE);
    assert_eq!(f.run_due().await, 1);
    let confirmed = f.anchor(3).await.unwrap();
    assert_eq!(confirmed.state, AnchorState::Confirmed);
    assert_eq!(confirmed.item_id.as_ref(), Some(&items[0].id));
    assert!(confirmed.confirmed_at.is_some());
    assert_eq!(f.ledger().await, [LedgerKind::Reserve, LedgerKind::Settle]);
    assert!(f.queued().await.is_empty(), "polling stops");
    // Anchors write no event.
    let state = f.world.uow.state().await;
    let kinds: BTreeSet<&str> = state
        .events
        .events
        .iter()
        .map(|e| e.kind.as_str())
        .collect();
    assert_eq!(kinds, BTreeSet::from(["audit.anchoring_updated"]));
}

#[tokio::test]
async fn the_next_anchor_waits_for_the_interval() {
    let f = fixture();
    f.enable().await;
    f.grant(10_000).await;
    f.sign(3).await;
    f.scan().await;
    f.run_due().await;
    f.mine();
    f.world.clock.advance(MINUTE);
    f.run_due().await;

    f.world.clock.advance(5 * MINUTE);
    f.sign(6).await;
    f.scan().await;
    assert!(f.queued().await.is_empty(), "within the interval");

    f.world.clock.advance(HOUR);
    f.sign(9).await;
    f.scan().await;
    let queued = f.queued().await;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].payload["seq"], 9, "the newest checkpoint");
    let anchors = f.anchors().await;
    assert_eq!(
        anchors,
        [(3, AnchorState::Confirmed), (9, AnchorState::Pending)]
    );
}

#[tokio::test]
async fn without_credits_the_anchor_is_skipped_and_retried_an_interval_later() {
    let f = fixture();
    f.enable().await;
    f.sign(2).await;
    f.scan().await;
    f.run_due().await;
    assert_eq!(f.anchors().await, [(2, AnchorState::SkippedNoCredits)]);
    assert!(f.world.arweave.items().is_empty(), "nothing uploaded");
    assert_eq!(f.ledger().await, Vec::new());

    f.scan().await;
    assert!(f.queued().await.is_empty(), "within the interval");

    f.world.clock.advance(HOUR);
    f.scan().await;
    let queued = f.queued().await;
    assert_eq!(queued.len(), 1);
    assert_eq!(
        queued[0].run_at,
        f.world.clock.now(),
        "an interval after the skip"
    );
    assert_eq!(f.anchors().await, [(2, AnchorState::Pending)]);

    f.grant(10_000).await;
    f.run_due().await;
    assert_eq!(f.anchors().await, [(2, AnchorState::Submitted)]);
}

#[tokio::test]
async fn the_interval_runs_from_the_anchor_not_from_its_checkpoint() {
    let f = fixture();
    f.grant(10_000).await;
    // An idle tenant: its newest checkpoint was signed long before anchoring is turned on.
    f.sign(3).await;
    f.world.clock.advance(2 * HOUR);
    f.enable().await;
    f.scan().await;
    f.run_due().await;
    f.mine();
    f.world.clock.advance(MINUTE);
    f.run_due().await;
    assert_eq!(f.anchors().await, [(3, AnchorState::Confirmed)]);

    f.world.clock.advance(5 * MINUTE);
    f.sign(4).await;
    f.scan().await;
    assert!(f.queued().await.is_empty(), "one anchor per interval");
    assert_eq!(f.anchors().await, [(3, AnchorState::Confirmed)]);

    f.world.clock.advance(HOUR);
    f.scan().await;
    assert_eq!(f.queued().await.len(), 1);
    assert_eq!(
        f.anchors().await,
        [(3, AnchorState::Confirmed), (4, AnchorState::Pending)]
    );
}

#[tokio::test]
async fn a_dead_poll_chain_is_revived_by_the_scan() {
    let f = fixture();
    f.enable().await;
    f.grant(10_000).await;
    f.sign(2).await;
    f.scan().await;
    f.run_due().await;
    assert_eq!(f.anchors().await, [(2, AnchorState::Submitted)]);
    let polls = f.queued().await;
    assert_eq!(polls.len(), 1);

    // While the poll is queued, the scan adds none.
    f.scan().await;
    assert_eq!(f.queued().await.len(), 1);

    // The poll dead-letters: nothing would ever poll the anchor again.
    {
        let state = f.world.uow.shared_state();
        let mut state = state.lock().await;
        state.jobs.jobs.get_mut(&polls[0].id).unwrap().state = JobState::Dead;
    }
    f.scan().await;
    let revived = f.queued().await;
    assert_eq!(revived.len(), 1, "one poll again");
    assert_eq!(revived[0].payload["seq"], 2);
    f.scan().await;
    assert_eq!(f.queued().await.len(), 1, "no second chain");

    // The revived chain still fails the anchor past its window and refunds it.
    f.world.clock.advance(Duration::from_hours(49));
    f.run_due().await;
    assert_eq!(f.anchors().await, [(2, AnchorState::Failed)]);
    assert_eq!(f.balance().await, Winston::new(10_000));
    assert_eq!(f.ledger().await, [LedgerKind::Reserve, LedgerKind::Refund]);
}

#[tokio::test]
async fn an_anchor_never_confirmed_in_the_window_fails_and_is_refunded() {
    let f = fixture();
    f.enable().await;
    f.grant(10_000).await;
    f.sign(2).await;
    f.scan().await;
    f.run_due().await;
    assert!(f.balance().await < Winston::new(10_000));

    f.world.clock.advance(Duration::from_hours(49));
    f.run_due().await;
    assert_eq!(f.anchors().await, [(2, AnchorState::Failed)]);
    assert_eq!(f.balance().await, Winston::new(10_000));
    assert_eq!(f.ledger().await, [LedgerKind::Reserve, LedgerKind::Refund]);
    assert_eq!(f.queued().await.len(), 0);
}

#[tokio::test]
async fn an_upload_failing_at_the_last_attempt_fails_and_is_refunded() {
    let f = fixture();
    f.enable().await;
    f.grant(10_000).await;
    f.sign(2).await;
    f.scan().await;
    let job = f.runner.claim().await.unwrap().unwrap();
    // An unreachable gateway: the attempt is retried and nothing is reserved.
    f.world.arweave.go_down();
    let handler = AnchorJob::new(f.ports.clone());
    let err = handler.run(&job).await.unwrap_err();
    assert!(err.retryable);
    assert_eq!(f.anchors().await, [(2, AnchorState::Pending)]);
    assert_eq!(f.ledger().await, Vec::new());

    // The price is known, the submission fails at the last attempt.
    f.world.arweave.come_back();
    let reserved = AnchorJob::new(AnchorPorts {
        arweave: Some(Arc::new(SubmitFails(f.world.arweave.clone()))),
        ..f.ports.clone()
    });
    let mut last = job.clone();
    last.attempts = last.max_attempts;
    reserved.run(&last).await.unwrap();
    assert_eq!(f.anchors().await, [(2, AnchorState::Failed)]);
    assert_eq!(f.balance().await, Winston::new(10_000));
    assert_eq!(f.ledger().await, [LedgerKind::Reserve, LedgerKind::Refund]);
}

/// The fake gateway, except that submissions fail.
#[derive(Debug)]
struct SubmitFails(Arc<crate::fakes::FakeArweave>);

#[async_trait::async_trait]
impl crate::ports::ArweavePort for SubmitFails {
    async fn price(&self, bytes: u64) -> Result<Winston, crate::AppError> {
        self.0.price(bytes).await
    }
    async fn submit(
        &self,
        _: Vec<crate::ports::arweave::DataItem>,
    ) -> Result<crate::ports::arweave::Submission, crate::AppError> {
        Err(crate::AppError::unavailable("the bundler is down"))
    }
    async fn submit_site(
        &self,
        files: Vec<crate::ports::arweave::SiteItem>,
        manifest: crate::ports::arweave::ManifestOptions,
    ) -> Result<crate::ports::arweave::SiteSubmission, crate::AppError> {
        self.0.submit_site(files, manifest).await
    }
    async fn status(
        &self,
        submission: &crate::ports::arweave::Submission,
    ) -> Result<crate::ports::arweave::ItemStatus, crate::AppError> {
        self.0.status(submission).await
    }
    async fn fetch_item(
        &self,
        id: &rustdrive_domain::ArweaveId,
    ) -> Result<bytes::Bytes, crate::AppError> {
        self.0.fetch_item(id).await
    }
    async fn query(
        &self,
        query: &crate::ports::arweave::ItemQuery,
    ) -> Result<crate::ports::arweave::ItemPage, crate::AppError> {
        self.0.query(query).await
    }
    fn wallet_address(&self) -> Option<String> {
        self.0.wallet_address()
    }
}

#[test]
fn credit_references_are_per_tenant_and_checkpoint() {
    use uuid::Uuid;
    let (a, b) = (
        TenantId::from_uuid(Uuid::from_u128(1)),
        TenantId::from_uuid(Uuid::from_u128(2)),
    );
    assert_eq!(super::credit_ref(a, 1), super::credit_ref(a, 1));
    assert_ne!(super::credit_ref(a, 1).id, super::credit_ref(a, 2).id);
    assert_ne!(super::credit_ref(a, 1).id, super::credit_ref(b, 1).id);
}

// Task 4.3: the verify step.

async fn anchored(f: &Fixture) {
    f.enable().await;
    f.grant(10_000).await;
    f.sign(3).await;
    f.scan().await;
    f.run_due().await;
    f.mine();
    f.world.clock.advance(MINUTE);
    f.run_due().await;
}

#[tokio::test]
async fn verify_checks_the_anchors_when_anchoring_is_enabled() {
    let f = fixture();
    let admin = f.world.admin_ctx("root");
    let publishing = f.world.publishing();
    let s = &f.world.services;
    assert_eq!(verify(s, &publishing, &admin, None).await.unwrap(), None);

    anchored(&f).await;
    let report = verify(s, &publishing, &admin, None).await.unwrap().unwrap();
    assert_eq!(report.status(), AnchorStatus::Ok);
    assert_eq!(report.checked, 1);
    assert_eq!(
        verify(s, &publishing, &admin, Some(false)).await.unwrap(),
        None
    );

    let member = f.world.ctx("bob");
    let err = verify(s, &publishing, &member, Some(true))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
}

#[tokio::test]
async fn deleted_anchor_rows_do_not_hide_an_anchor() {
    let f = fixture();
    anchored(&f).await;
    {
        let state = f.world.uow.shared_state();
        state.lock().await.audit_anchors.anchors.clear();
    }
    let report = anchor_step(
        &*f.world.uow,
        &*f.world.audit,
        Some(&*f.world.arweave),
        f.tenant(),
        Some(true),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(report.checked, 1);
    assert_eq!(report.status(), AnchorStatus::Ok);
}

#[tokio::test]
async fn a_lost_anchor_is_missing_and_a_down_gateway_unchecked() {
    let f = fixture();
    anchored(&f).await;
    let uow: &dyn UnitOfWork = &*f.world.uow;
    let log: &dyn AuditLog = &*f.world.audit;
    let id = f.world.arweave.items()[0].id.clone();
    f.world.arweave.forget(&id);
    let report = anchor_step(uow, log, Some(&*f.world.arweave), f.tenant(), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.missing, [3]);
    assert_eq!(report.status(), AnchorStatus::Failed);

    f.world.arweave.go_down();
    let report = anchor_step(uow, log, Some(&*f.world.arweave), f.tenant(), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.status(), AnchorStatus::Unchecked);
    let off = anchor_step(uow, log, None, f.tenant(), Some(true))
        .await
        .unwrap();
    assert_eq!(off.unwrap().status(), AnchorStatus::Unchecked);
}
