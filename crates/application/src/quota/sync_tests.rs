//! The plan sync and the reconcile over the fakes (tasks 2.6, 3.2 to 3.5): fail open, the
//! residency gate, configuration changes, operator plans, levels moved by a sync, drift
//! correction and the daily snapshots with a fake clock.

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{EventKind, OrgId, PlanName, PlanStatus, SubjectId, TenantId, Timestamp};
use time::macros::{date, datetime};

use super::operator::{self, OverrideChange, RecordedPlan};
use super::tests::support::{level_events, stored_sum, tenant_bytes, user_bytes};
use super::*;
use crate::fakes::{FakeResidency, FakeWorld};
use crate::jobs::{JobHandler, SingletonTask};
use crate::ports::job_queue::Job;
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::{
    Clock, DirectoryError, Entitlement, EntitlementDirectory, InitialPlan, TenantQuota, UsageDelta,
};
use crate::uow::UnitOfWork;
use crate::usecases::tree::delete_node;
use crate::usecases::upload::testing::{provision_keys, upload_bytes};
use crate::usecases::upload::{SimpleUpload, simple_upload, target_from};

const GB: u64 = 1 << 30;
const TB: u64 = 1 << 40;
const MINUTE: Duration = Duration::from_mins(1);

/// Plans `free` (10 GB), `pro` (1 TB) and `team` (`team` bytes).
fn plans(team: u64) -> QuotaSettings {
    let mut settings = QuotaSettings::default();
    for (name, bytes) in [("free", 10 * GB), ("pro", TB), ("team", team)] {
        let limits = PlanLimits {
            storage_bytes: bytes,
        };
        settings
            .plans
            .insert(PlanName::parse(name).unwrap(), limits);
    }
    settings
}

/// A scripted entitlement directory.
#[derive(Debug)]
struct Directory {
    answer: Mutex<Result<Vec<Entitlement>, DirectoryError>>,
    delay: Mutex<Duration>,
}

impl Directory {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            answer: Mutex::new(Ok(Vec::new())),
            delay: Mutex::new(Duration::ZERO),
        })
    }

    fn grants(&self, grants: Vec<Entitlement>) {
        *self.answer.lock().unwrap() = Ok(grants);
    }

    fn fail(&self, error: DirectoryError) {
        *self.answer.lock().unwrap() = Err(error);
    }
}

#[async_trait]
impl EntitlementDirectory for Directory {
    fn source(&self) -> PlanStatus {
        PlanStatus::Entitled
    }

    async fn organization_entitlements(
        &self,
        _org: &OrgId,
        product_key: &str,
    ) -> Result<Vec<Entitlement>, DirectoryError> {
        assert_eq!(product_key, "rustdrive");
        let delay = *self.delay.lock().unwrap();
        tokio::time::sleep(delay).await;
        self.answer.lock().unwrap().clone()
    }
}

/// An organization grant of `plan` to `org`.
fn grant(org: &OrgId, plan: &str) -> Entitlement {
    Entitlement {
        id: format!("e-{plan}"),
        product_key: "rustdrive".into(),
        plan: plan.into(),
        status: "active".into(),
        organization_id: Some(org.as_str().to_owned()),
        user_id: None,
        expires_at: None,
        revoked_at: None,
    }
}

struct Env {
    world: FakeWorld,
    directory: Arc<Directory>,
    quotas: QuotaSettings,
}

impl Env {
    /// The world's tenant with its quota rows as tenant creation writes them.
    async fn new(quotas: QuotaSettings) -> Self {
        let world = FakeWorld::new();
        let mut tx = world.uow.begin().await.unwrap();
        let now = world.clock.now();
        let tenant = world.tenant();
        let initial = quotas.initial_plan();
        tx.quotas()
            .init_tenant(tenant, &initial, now)
            .await
            .unwrap();
        tx.usage().init_tenant(tenant, true, now).await.unwrap();
        tx.commit().await.unwrap();
        Self {
            world,
            directory: Directory::new(),
            quotas,
        }
    }

    fn sync(&self) -> PlanSync {
        self.sync_with(self.quotas.clone())
    }

    fn sync_with(&self, quotas: QuotaSettings) -> PlanSync {
        PlanSync::new(
            self.world.uow.clone(),
            self.directory.clone(),
            self.world.clock.clone(),
            quotas,
            SyncSettings::default(),
        )
    }

    fn tenant(&self) -> TenantId {
        self.world.tenant()
    }

    async fn org(&self) -> OrgId {
        let mut tx = self.world.uow.begin().await.unwrap();
        tx.tenants().get(self.tenant()).await.unwrap().unwrap().org
    }

    async fn quota(&self) -> TenantQuota {
        let mut tx = self.world.uow.begin().await.unwrap();
        tx.quotas().get(self.tenant()).await.unwrap().unwrap()
    }

    async fn plan(&self) -> (Option<String>, PlanStatus, Option<u64>) {
        let q = self.quota().await;
        let plan = q.plan.map(|p| p.as_str().to_owned());
        (plan, q.plan_status, q.plan_limit_bytes)
    }

    async fn plan_changes(&self) -> Vec<rustdrive_domain::Event> {
        self.world.uow.events_of(EventKind::QuotaPlanChanged).await
    }

    /// Stores `bytes` against alice.
    async fn store(&self, bytes: u64) {
        let mut tx = self.world.uow.begin().await.unwrap();
        let meter = Meter::new(&self.quotas.levels, None, self.world.clock.now());
        let alice = SubjectId::new("alice");
        charge(tx.as_mut(), meter, self.tenant(), &alice, bytes)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
}

fn pro(team: u64) -> QuotaSettings {
    plans(team)
}

/// A guard held for ever.
#[derive(Debug)]
struct Held;

#[async_trait]
impl SingletonGuard for Held {
    async fn still_held(&mut self) -> bool {
        true
    }

    async fn release(self: Box<Self>) -> Result<(), crate::AppError> {
        Ok(())
    }
}

#[tokio::test]
async fn a_new_tenant_gets_its_organizations_plan() {
    let env = Env::new(pro(5 * TB)).await;
    assert_eq!(env.plan().await.0.as_deref(), Some("free"));
    env.directory.grants(vec![grant(&env.org().await, "pro")]);

    let outcome = env.sync().sync_tenant(env.tenant()).await.unwrap();

    assert_eq!(outcome, SyncOutcome::Synced { changed: true });
    assert_eq!(
        env.plan().await,
        (Some("pro".into()), PlanStatus::Entitled, Some(TB))
    );
    let quota = env.quota().await;
    assert_eq!(quota.entitlement_id.as_deref(), Some("e-pro"));
    assert_eq!(quota.synced_at, Some(env.world.clock.now()));
    let changes = env.plan_changes().await;
    assert_eq!(changes.len(), 1);
    let change = &changes[0];
    assert!(change.audited, "quota.plan_changed is audited");
    assert_eq!(change.actor, None);
    assert_eq!(change.payload["previousPlan"], "free");
    assert_eq!(change.payload["plan"], "pro");
    assert_eq!(change.payload["limitBytes"], TB);
    assert_eq!(change.payload["reason"], "sync");
    // The same answer again changes nothing and writes nothing.
    let again = env.sync().sync_tenant(env.tenant()).await.unwrap();
    assert_eq!(again, SyncOutcome::Synced { changed: false });
    assert_eq!(env.plan_changes().await.len(), 1);
}

/// Task 3.3: Pyloros answering 503 for an hour keeps `pro`, its limit and its entitlement;
/// each failure is recorded and nothing is refused that fits the cached limit.
#[tokio::test]
async fn pyloros_down_for_an_hour_keeps_the_cached_plan() {
    let env = Env::new(pro(5 * TB)).await;
    env.directory.grants(vec![grant(&env.org().await, "pro")]);
    let sync = env.sync();
    sync.sync_tenant(env.tenant()).await.unwrap();
    let synced_at = env.quota().await.synced_at;
    env.directory
        .fail(DirectoryError::Unavailable("Pyloros answered 503".into()));

    for _ in 0..4 {
        env.world.clock.advance(15 * MINUTE);
        sync.tick(&mut Held).await.unwrap();
    }

    assert_eq!(
        env.plan().await,
        (Some("pro".into()), PlanStatus::Entitled, Some(TB))
    );
    let quota = env.quota().await;
    assert_eq!(quota.entitlement_id.as_deref(), Some("e-pro"));
    assert_eq!(quota.synced_at, synced_at, "no successful sync since");
    assert_eq!(quota.sync_failures, 4);
    assert!(quota.sync_error.unwrap().contains("503"));
    assert_eq!(env.plan_changes().await.len(), 1, "only the first sync");
    // Writes within the cached limit go on.
    env.store(50 * GB).await;
    // Back up: the next sync clears the error.
    env.directory.grants(vec![grant(&env.org().await, "pro")]);
    env.world.clock.advance(15 * MINUTE);
    sync.tick(&mut Held).await.unwrap();
    let quota = env.quota().await;
    assert_eq!((quota.sync_failures, quota.sync_error), (0, None));
}

#[tokio::test]
async fn a_refused_credential_keeps_the_plan_and_reports_unauthorized() {
    let env = Env::new(pro(5 * TB)).await;
    env.directory.grants(vec![grant(&env.org().await, "pro")]);
    env.sync().sync_tenant(env.tenant()).await.unwrap();
    env.directory
        .fail(DirectoryError::Unauthorized("401 Unauthorized".into()));

    let outcome = env.sync().sync_tenant(env.tenant()).await.unwrap();

    assert!(matches!(
        outcome,
        SyncOutcome::Failed(DirectoryError::Unauthorized(_))
    ));
    assert_eq!(
        env.plan().await,
        (Some("pro".into()), PlanStatus::Unauthorized, Some(TB))
    );
}

#[tokio::test(start_paused = true)]
async fn a_lookup_past_the_timeout_keeps_the_plan() {
    let env = Env::new(pro(5 * TB)).await;
    env.directory.grants(vec![grant(&env.org().await, "team")]);
    *env.directory.delay.lock().unwrap() = Duration::from_secs(30);

    let outcome = env.sync().sync_tenant(env.tenant()).await.unwrap();

    assert_eq!(outcome, SyncOutcome::Failed(DirectoryError::Timeout));
    assert_eq!(env.plan().await.0.as_deref(), Some("free"));
}

/// Task 3.3: a fenced or importing (or departed) tenant is left alone by the sync and its job.
#[tokio::test]
async fn a_tenant_not_active_here_is_skipped() {
    for residency in [FakeResidency::Fenced, FakeResidency::NotHere] {
        let env = Env::new(pro(5 * TB)).await;
        env.directory.grants(vec![grant(&env.org().await, "pro")]);
        env.world
            .uow
            .set_residency(env.tenant(), Some(residency))
            .await;
        let before = env.quota().await;

        let outcome = env.sync().sync_tenant(env.tenant()).await.unwrap();
        env.sync().tick(&mut Held).await.unwrap();

        assert_eq!(outcome, SyncOutcome::Skipped, "{residency:?}");
        assert_eq!(env.quota().await, before, "{residency:?}");
        assert_eq!(env.plan_changes().await.len(), 0);
        env.world.uow.set_residency(env.tenant(), None).await;
        let synced = env.sync().sync_tenant(env.tenant()).await.unwrap();
        assert_eq!(synced, SyncOutcome::Synced { changed: true });
    }
}

/// Task 3.3: a plan's size changed in the configuration applies at the next pass, even while
/// Pyloros does not answer.
#[tokio::test]
async fn a_plans_new_size_applies_without_pyloros() {
    let env = Env::new(pro(5 * TB)).await;
    env.directory.grants(vec![grant(&env.org().await, "team")]);
    env.sync().sync_tenant(env.tenant()).await.unwrap();
    assert_eq!(env.plan().await.2, Some(5 * TB));
    env.directory
        .fail(DirectoryError::Unavailable("connection refused".into()));
    let resized = env.sync_with(pro(8 * TB));

    env.world.clock.advance(16 * MINUTE);
    resized.tick(&mut Held).await.unwrap();

    assert_eq!(
        env.plan().await,
        (Some("team".into()), PlanStatus::Entitled, Some(8 * TB))
    );
    assert_eq!(env.quota().await.entitlement_id.as_deref(), Some("e-team"));
    let changes = env.plan_changes().await;
    let last = changes.last().unwrap();
    assert_eq!(last.payload["reason"], "configuration");
    assert_eq!(last.payload["previousLimitBytes"], 5 * TB);
    assert_eq!(last.payload["limitBytes"], 8 * TB);
    // Unchanged configuration: nothing more.
    env.world.clock.advance(16 * MINUTE);
    resized.tick(&mut Held).await.unwrap();
    assert_eq!(env.plan_changes().await.len(), changes.len());
}

/// A migrated tenant never synced is on the fallback plan even when the first lookup fails.
#[tokio::test]
async fn a_tenant_never_synced_gets_the_fallback_plan_when_the_lookup_fails() {
    let env = Env::new(pro(5 * TB)).await;
    {
        let none = InitialPlan {
            plan: None,
            limit_bytes: None,
        };
        let state = env.world.uow.shared_state();
        state.lock().await.usage.tenants.remove(&env.tenant());
        let mut tx = env.world.uow.begin().await.unwrap();
        tx.quotas()
            .init_tenant(env.tenant(), &none, env.world.clock.now())
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    env.directory
        .fail(DirectoryError::Unavailable("connection refused".into()));

    env.sync().sync_tenant(env.tenant()).await.unwrap();

    assert_eq!(
        env.plan().await,
        (Some("free".into()), PlanStatus::Fallback, Some(10 * GB))
    );
    assert_eq!(env.quota().await.synced_at, None);
}

#[tokio::test]
async fn a_revoked_entitlement_falls_back_and_an_unknown_plan_is_reported() {
    let env = Env::new(pro(5 * TB)).await;
    let org = env.org().await;
    env.directory.grants(vec![grant(&org, "pro")]);
    env.sync().sync_tenant(env.tenant()).await.unwrap();
    let mut revoked = grant(&org, "pro");
    revoked.status = "revoked".into();
    revoked.revoked_at = Some(env.world.clock.now());
    env.directory.grants(vec![revoked]);

    env.sync().sync_tenant(env.tenant()).await.unwrap();

    assert_eq!(
        env.plan().await,
        (Some("free".into()), PlanStatus::Fallback, Some(10 * GB))
    );
    let last = env.plan_changes().await.pop().unwrap();
    assert_eq!(last.payload["previousPlan"], "pro");
    assert_eq!(last.payload["plan"], "free");

    env.directory.grants(vec![grant(&org, "enterprise")]);
    env.sync().sync_tenant(env.tenant()).await.unwrap();
    assert_eq!(
        env.plan().await,
        (Some("free".into()), PlanStatus::UnknownPlan, Some(10 * GB))
    );
    let mut tx = env.world.uow.begin().await.unwrap();
    assert_eq!(tx.quotas().sync_health().await.unwrap().unknown_plan, 1);
}

/// Task 2.6: a sync lowering the limit below the stored bytes writes `quota.exceeded` in its
/// transaction; a later upgrade clears it.
#[tokio::test]
async fn a_downgrade_by_the_sync_writes_exceeded() {
    let env = Env::new(pro(5 * TB)).await;
    let org = env.org().await;
    env.directory.grants(vec![grant(&org, "pro")]);
    env.sync().sync_tenant(env.tenant()).await.unwrap();
    env.store(50 * GB).await;
    assert_eq!(level_events(&env.world).await, Vec::<EventKind>::new());

    env.directory.grants(vec![grant(&org, "free")]);
    env.sync().sync_tenant(env.tenant()).await.unwrap();

    assert_eq!(level_events(&env.world).await, [EventKind::QuotaExceeded]);
    let exceeded = env
        .world
        .uow
        .events_of(EventKind::QuotaExceeded)
        .await
        .pop()
        .unwrap();
    assert_eq!(exceeded.payload["scope"], "tenant");
    assert_eq!(exceeded.payload["plan"], "free");
    assert_eq!(exceeded.payload["limitBytes"], 10 * GB);
    assert_eq!(exceeded.payload["usedBytes"], 50 * GB);

    env.directory.grants(vec![grant(&org, "pro")]);
    env.sync().sync_tenant(env.tenant()).await.unwrap();
    assert_eq!(
        level_events(&env.world).await,
        [EventKind::QuotaExceeded, EventKind::QuotaCleared]
    );
}

#[tokio::test]
async fn the_job_syncs_its_tenant() {
    let env = Env::new(pro(5 * TB)).await;
    env.directory.grants(vec![grant(&env.org().await, "pro")]);
    let job = PlanSyncJob::new(Arc::new(env.sync()));
    assert_eq!(job.kind(), PLAN_SYNC_TENANT_KIND);
    let queued = plan_sync_job(
        rustdrive_domain::JobId::from_uuid(uuid::Uuid::from_u128(9)),
        env.tenant(),
        env.world.clock.now(),
    );
    let mut tx = env.world.uow.begin().await.unwrap();
    let id = tx.jobs().enqueue(&queued).await.unwrap();
    tx.commit().await.unwrap();
    let state = env.world.uow.state().await;
    let stored: Job = state.jobs.jobs.get(&id).unwrap().clone();
    drop(state);

    job.run(&stored).await.unwrap();
    assert_eq!(env.plan().await.0.as_deref(), Some("pro"));
    // A failed lookup completes the job too: the singleton retries.
    env.directory
        .fail(DirectoryError::Unavailable("down".into()));
    job.run(&stored).await.unwrap();
}

#[test]
fn a_pass_takes_one_interval() {
    let env_quotas = QuotaSettings::default();
    let world = FakeWorld::new();
    let sync = PlanSync::new(
        world.uow.clone(),
        Directory::new(),
        world.clock.clone(),
        env_quotas,
        SyncSettings::default(),
    );
    // 15 ticks per 15-minute interval.
    assert_eq!(sync.batch(1_500), 100);
    assert_eq!(sync.batch(3), 4, "at least one round of lookups");
}

/// Operator mode: the recorded plan applies at once (audited as the operator), expires at its
/// time through the sync, and an unknown recorded plan is reported.
#[tokio::test]
async fn an_operator_plan_applies_at_once_and_expires_through_the_sync() {
    let env = Env::new(pro(5 * TB)).await;
    let org = env.org().await;
    let actor = SubjectId::new("operator:cli");
    let now = env.world.clock.now();
    let recorded = RecordedPlan {
        plan: PlanName::parse("pro").unwrap(),
        expires_at: Some(now + Duration::from_hours(2)),
    };

    let quota = operator::record_plan(
        &*env.world.uow,
        &env.quotas,
        (&org, Some(&recorded)),
        &actor,
        now,
    )
    .await
    .unwrap();

    assert_eq!(quota.plan.as_ref().map(PlanName::as_str), Some("pro"));
    assert_eq!(quota.plan_status, PlanStatus::Operator);
    assert_eq!(quota.plan_limit_bytes, Some(TB));
    let change = env.plan_changes().await.pop().unwrap();
    assert_eq!(change.actor.as_ref(), Some(&actor));
    assert!(change.audited);
    assert_eq!(change.payload["reason"], "operator");

    let operator_sync = PlanSync::new(
        env.world.uow.clone(),
        Arc::new(OperatorPlans::new(env.world.uow.clone())),
        env.world.clock.clone(),
        env.quotas.clone(),
        SyncSettings::default(),
    );
    env.world.clock.advance(Duration::from_hours(1));
    operator_sync.sync_tenant(env.tenant()).await.unwrap();
    assert_eq!(
        env.plan().await.0.as_deref(),
        Some("pro"),
        "not expired yet"
    );
    env.world.clock.advance(Duration::from_hours(2));
    operator_sync.sync_tenant(env.tenant()).await.unwrap();
    assert_eq!(
        env.plan().await,
        (Some("free".into()), PlanStatus::Fallback, Some(10 * GB))
    );

    let unknown = RecordedPlan {
        plan: PlanName::parse("enterprise").unwrap(),
        expires_at: None,
    };
    let quota = operator::record_plan(
        &*env.world.uow,
        &env.quotas,
        (&org, Some(&unknown)),
        &actor,
        env.world.clock.now(),
    )
    .await
    .unwrap();
    assert_eq!(quota.plan_status, PlanStatus::UnknownPlan);
    assert_eq!(
        quota.operator_plan.as_ref().map(PlanName::as_str),
        Some("enterprise")
    );
}

/// A command that writes while a move fences the tenant, or on a shard that does not hold it,
/// is refused and changes nothing: past the fence it would be lost at the cut-over.
#[tokio::test]
async fn operator_changes_are_refused_unless_the_tenant_is_active_here() {
    let env = Env::new(pro(5 * TB)).await;
    let org = env.org().await;
    let actor = SubjectId::new("operator:cli");
    let now = env.world.clock.now();
    let (uow, quotas) = (&*env.world.uow, &env.quotas);
    let recorded = RecordedPlan {
        plan: PlanName::parse("pro").unwrap(),
        expires_at: None,
    };
    let change = OverrideChange {
        bytes: Some(1),
        reason: "late",
    };
    let before = env.quota().await;

    for residency in [FakeResidency::Fenced, FakeResidency::NotHere] {
        env.world
            .uow
            .set_residency(env.tenant(), Some(residency))
            .await;
        let job = rustdrive_domain::JobId::from_uuid(uuid::Uuid::from_u128(1));
        let refused = [
            operator::record_plan(uow, quotas, (&org, Some(&recorded)), &actor, now)
                .await
                .err(),
            operator::set_override(uow, quotas, (&org, change), &actor, now)
                .await
                .err(),
            operator::request_sync(uow, &org, job, now).await.err(),
        ];
        for err in refused {
            let code = err.expect("refused").code();
            assert_eq!(code, crate::error::ErrorCode::TenantMoving);
        }
    }

    assert_eq!(env.quota().await, before);
    assert_eq!(env.plan_changes().await, Vec::new());
}

#[tokio::test]
async fn an_override_replaces_the_limit_and_moves_the_level() {
    let env = Env::new(pro(5 * TB)).await;
    let org = env.org().await;
    env.store(9 * GB).await;
    let actor = SubjectId::new("operator:cli");
    let now = env.world.clock.now();

    let quota = operator::set_override(
        &*env.world.uow,
        &env.quotas,
        (
            &org,
            OverrideChange {
                bytes: Some(8 * GB),
                reason: "abuse investigation",
            },
        ),
        &actor,
        now,
    )
    .await
    .unwrap();

    assert_eq!(quota.effective_limit(), Some(8 * GB));
    let set = env
        .world
        .uow
        .events_of(EventKind::QuotaOverrideSet)
        .await
        .pop()
        .unwrap();
    assert!(set.audited);
    assert_eq!(set.actor.as_ref(), Some(&actor));
    assert_eq!(set.payload["reason"], "abuse investigation");
    assert_eq!(set.payload["overrideBytes"]["new"], 8 * GB);
    assert_eq!(
        level_events(&env.world).await,
        [EventKind::QuotaWarning, EventKind::QuotaExceeded]
    );

    let clear = OverrideChange {
        bytes: None,
        reason: "investigation closed",
    };
    let cleared = operator::set_override(&*env.world.uow, &env.quotas, (&org, clear), &actor, now)
        .await
        .unwrap();
    assert_eq!(cleared.effective_limit(), Some(10 * GB));
    let clearing = env.world.uow.events_of(EventKind::QuotaOverrideSet).await;
    assert_eq!(clearing[1].payload["reason"], "investigation closed");
    assert_eq!(
        clearing[1].payload["overrideBytes"]["new"],
        serde_json::Value::Null
    );
    let missing = OrgId::new("org-nobody");
    let err = operator::status(&*env.world.uow, &missing)
        .await
        .unwrap_err();
    assert_eq!(err.code(), crate::error::ErrorCode::NotFound);
    let blank = operator::set_override(
        &*env.world.uow,
        &env.quotas,
        (
            &org,
            OverrideChange {
                bytes: Some(1),
                reason: " ",
            },
        ),
        &actor,
        now,
    )
    .await;
    assert_eq!(
        blank.unwrap_err().code(),
        crate::error::ErrorCode::InvalidRequest
    );
}

// The reconcile.

/// Alice's shared world with keys, a personal drive and plans.
async fn uploads_env() -> (Env, rustdrive_domain::Node) {
    let env = Env::new(pro(5 * TB)).await;
    provision_keys(&env.world).await;
    let (_, root) = env.world.personal_drive("alice").await;
    (env, root)
}

fn reconcile(env: &Env) -> UsageReconcile {
    UsageReconcile::new(
        env.world.uow.clone(),
        env.world.uow.clone(),
        env.world.clock.clone(),
        env.quotas.levels.clone(),
        ReconcileSettings::default(),
    )
}

/// Shifts the counters of the tenant and of `subject` by `drift`, as a manual fix would.
async fn inject(env: &Env, subject: &str, drift: i64) {
    let state = env.world.uow.shared_state();
    let mut state = state.lock().await;
    let row = state.usage.tenants.get_mut(&env.tenant()).unwrap();
    row.logical = row.logical.saturating_add_signed(drift);
    let key = (env.tenant(), SubjectId::new(subject));
    let user = state.usage.users.entry(key).or_default();
    user.logical = user.logical.saturating_add_signed(drift);
}

/// Task 3.4 over the fakes: drift on both scopes is corrected, `usage.corrected` records the
/// change, an idle user row goes, and a dry run changes nothing.
#[tokio::test]
async fn the_reconcile_corrects_drift() {
    let (env, root) = uploads_env().await;
    let ctx = env.world.ctx("alice");
    upload_bytes(&env.world, &ctx, root.id, "a.txt", &[7; 100]).await;
    inject(&env, "alice", -40).await;
    inject(&env, "ghost", 0).await;
    let reconcile = reconcile(&env);

    let dry = reconcile
        .reconcile_tenant(env.tenant(), true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        dry.tenant,
        UsageDelta {
            logical: 40,
            reserved: 0
        }
    );
    assert_eq!(
        tenant_bytes(&env.world, env.tenant()).await.0,
        60,
        "dry run"
    );

    let drift = reconcile
        .reconcile_tenant(env.tenant(), false)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(drift, dry);
    assert_eq!(
        drift.users,
        [(
            SubjectId::new("alice"),
            UsageDelta {
                logical: 40,
                reserved: 0
            }
        )]
    );
    let stored = stored_sum(&env.world, env.tenant()).await;
    assert_eq!(tenant_bytes(&env.world, env.tenant()).await, (stored, 0));
    assert_eq!(
        user_bytes(&env.world, env.tenant(), "alice").await,
        (stored, 0)
    );
    let state = env.world.uow.state().await;
    let ghost = (env.tenant(), SubjectId::new("ghost"));
    assert!(!state.usage.users.contains_key(&ghost), "idle row deleted");
    drop(state);
    let corrected = env.world.uow.events_of(EventKind::UsageCorrected).await;
    assert_eq!(corrected.len(), 1);
    assert!(!corrected[0].audited);
    assert_eq!(corrected[0].payload["logicalBytes"]["old"], 60);
    assert_eq!(corrected[0].payload["logicalBytes"]["new"], stored);
    assert_eq!(corrected[0].payload["users"][0]["subject"], "alice");

    // Nothing drifted: no event.
    let again = reconcile
        .reconcile_tenant(env.tenant(), false)
        .await
        .unwrap()
        .unwrap();
    assert!(again.is_zero());
    assert_eq!(
        env.world
            .uow
            .events_of(EventKind::UsageCorrected)
            .await
            .len(),
        1
    );
}

/// A migrated tenant (never reconciled) is not enforced until its first reconcile, which
/// enforces it and writes the level its usage is at.
#[tokio::test]
async fn the_first_reconcile_enforces_a_migrated_tenant() {
    let (env, root) = uploads_env().await;
    {
        let state = env.world.uow.shared_state();
        let mut state = state.lock().await;
        let row = state.usage.tenants.get_mut(&env.tenant()).unwrap();
        row.reconciled_at = None;
        row.plan_limit_bytes = Some(100);
    }
    let ctx = env.world.ctx("alice");
    upload_bytes(&env.world, &ctx, root.id, "a.txt", &[7; 90]).await;
    assert_eq!(level_events(&env.world).await, Vec::<EventKind>::new());
    let state = env.world.uow.shared_state();
    state
        .lock()
        .await
        .usage
        .tenants
        .get_mut(&env.tenant())
        .unwrap()
        .logical = 0;

    reconcile(&env).tick(&mut Held).await.unwrap();

    let mut tx = env.world.uow.begin().await.unwrap();
    let usage = tx.usage().tenant(env.tenant()).await.unwrap().unwrap();
    assert!(usage.enforced());
    assert_eq!(usage.counters.logical, 90);
    drop(tx);
    assert_eq!(level_events(&env.world).await, [EventKind::QuotaWarning]);
    let target = target_from(Some(root.id), Some("b.txt".into()), None).unwrap();
    let cmd = SimpleUpload {
        target,
        mime_type: "text/plain".into(),
        body: Box::pin(futures::stream::iter([Ok(bytes::Bytes::from_static(
            &[1; 20],
        ))])),
    };
    let err = simple_upload(&env.world.services, &ctx, cmd)
        .await
        .unwrap_err();
    assert_eq!(err.code(), crate::error::ErrorCode::QuotaExceeded);
}

#[tokio::test]
async fn the_reconcile_skips_a_tenant_not_active_here() {
    let (env, root) = uploads_env().await;
    upload_bytes(&env.world, &env.world.ctx("alice"), root.id, "a", &[1; 10]).await;
    inject(&env, "alice", 5).await;
    env.world
        .uow
        .set_residency(env.tenant(), Some(FakeResidency::NotHere))
        .await;

    let skipped = reconcile(&env)
        .reconcile_tenant(env.tenant(), false)
        .await
        .unwrap();

    assert_eq!(skipped, None);
    assert_eq!(tenant_bytes(&env.world, env.tenant()).await.0, 15);
}

async fn snapshots(env: &Env) -> Vec<crate::ports::DailyUsage> {
    let state = env.world.uow.state().await;
    state.usage_reports.snapshots.values().cloned().collect()
}

/// Task 3.5: across midnight the first reconcile writes the day that ended, with its peak and
/// closing figures, and starts a new peak.
#[tokio::test]
async fn a_snapshot_after_midnight_holds_the_days_peak_and_close() {
    let (env, root) = uploads_env().await;
    let ctx = env.world.ctx("alice");
    env.world.clock.set(datetime!(2026-12-14 10:00 UTC));
    let reconcile = reconcile(&env);
    reconcile.tick(&mut Held).await.unwrap();
    upload_bytes(&env.world, &ctx, root.id, "keep", &[1; 70]).await;
    let gone = upload_bytes(&env.world, &ctx, root.id, "gone", &[2; 10]).await;
    delete_node(&env.world.services, &ctx, gone.node.id)
        .await
        .unwrap();
    env.world.clock.set(datetime!(2026-12-14 23:00 UTC));
    reconcile
        .reconcile_tenant(env.tenant(), false)
        .await
        .unwrap();
    assert_eq!(
        snapshots(&env).await.len(),
        1,
        "only the day before the first visit"
    );

    env.world.clock.set(datetime!(2026-12-15 00:30 UTC));
    reconcile
        .reconcile_tenant(env.tenant(), false)
        .await
        .unwrap();

    let snapshot = snapshots(&env).await.pop().unwrap();
    assert_eq!(snapshot.day, date!(2026 - 12 - 14));
    assert_eq!((snapshot.peak, snapshot.logical), (80, 70));
    assert_eq!(snapshot.versions, 1);
    assert_eq!(snapshot.taken_at, datetime!(2026-12-15 00:30 UTC));
    assert_eq!(snapshot.plan.as_ref().map(PlanName::as_str), Some("free"));
    assert_eq!(snapshot.limit, Some(10 * GB));
    let mut tx = env.world.uow.begin().await.unwrap();
    assert_eq!(
        tx.usage().tenant(env.tenant()).await.unwrap().unwrap().peak,
        70
    );
}

/// Task 3.5: no worker from 23:00 to 03:00: the day is written at 03:00 with that time; days
/// missed entirely are not back-filled; snapshots older than the retention are pruned.
#[tokio::test]
async fn a_late_snapshot_carries_its_time_and_old_ones_are_pruned() {
    let (env, _) = uploads_env().await;
    let reconcile = reconcile(&env);
    env.world.clock.set(datetime!(2026-12-14 23:00 UTC));
    reconcile
        .reconcile_tenant(env.tenant(), false)
        .await
        .unwrap();
    env.world.clock.set(datetime!(2026-12-15 03:00 UTC));
    reconcile
        .reconcile_tenant(env.tenant(), false)
        .await
        .unwrap();
    let days: Vec<_> = snapshots(&env)
        .await
        .iter()
        .map(|s| (s.day, s.taken_at))
        .collect();
    assert_eq!(
        days.last(),
        Some(&(date!(2026 - 12 - 14), datetime!(2026-12-15 03:00 UTC)))
    );

    // Three days without a worker: only the day before the visit is written.
    env.world.clock.set(datetime!(2026-12-19 01:00 UTC));
    reconcile
        .reconcile_tenant(env.tenant(), false)
        .await
        .unwrap();
    let days: Vec<_> = snapshots(&env).await.iter().map(|s| s.day).collect();
    assert!(!days.contains(&date!(2026 - 12 - 16)));
    assert_eq!(days.last(), Some(&date!(2026 - 12 - 18)));

    // 400 days later the oldest are pruned with the next visit.
    let mut old = snapshots(&env).await.pop().unwrap();
    old.day = date!(2025 - 11 - 12);
    let mut kept = old.clone();
    kept.day = date!(2025 - 11 - 15);
    for s in [&old, &kept] {
        let mut tx = env.world.uow.begin().await.unwrap();
        tx.usage_snapshots().insert(env.tenant(), s).await.unwrap();
        tx.commit().await.unwrap();
    }
    env.world.clock.set(datetime!(2026-12-19 02:00 UTC));
    reconcile
        .reconcile_tenant(env.tenant(), false)
        .await
        .unwrap();
    let days: Vec<_> = snapshots(&env).await.iter().map(|s| s.day).collect();
    assert!(!days.contains(&date!(2025 - 11 - 12)), "{days:?}");
    assert!(days.contains(&date!(2025 - 11 - 15)), "{days:?}");
}

/// A tenant created today has no day to record yet.
#[tokio::test]
async fn a_tenant_created_today_gets_no_snapshot() {
    let (env, _) = uploads_env().await;
    let created: Timestamp = env.world.clock.now();
    env.world.clock.set(created + Duration::from_hours(1));
    reconcile(&env)
        .reconcile_tenant(env.tenant(), false)
        .await
        .unwrap();
    assert_eq!(snapshots(&env).await, Vec::new());
}
