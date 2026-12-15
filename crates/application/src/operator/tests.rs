//! The operator use cases over the fakes (tui-console K21, "Use cases" row).

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use rustdrive_domain::shard::{
    MoveMode, MoveStep, Placement, PlacementEpoch, PlacementState, Residency, RouteKey,
    RoutingKeyKind, Shard, ShardId, ShardState, VerifyMode,
};
use rustdrive_domain::{
    InstallPermission, OrgId, Permission, Rate, Role, Scope, SubjectId, TenantId,
};
use serde_json::json;
use uuid::Uuid;

use super::*;
use crate::fakes::tenant_directory::FakeTenantDirectory;
use crate::fakes::{
    FakeClock, FakeIds, FakeOperatorCatalog, FakeRateLimiter, FakeShardReports, ShardMode,
};
use crate::ports::operator_catalog::{MoveListing, PlacementFilter};
use crate::ports::page::PageRequest;
use crate::ports::tenant_moves::{MoveId, TenantMove};
use crate::tenancy::reports::{AuditState, JobBacklog, TenantUsage};

/// A string seeded into every tenant-content field the ports carry (K14).
const MARKER: &str = "MARKER-7f3a-tenant-content";

fn shard(id: &str) -> ShardId {
    ShardId::parse(id).unwrap()
}

fn tid(n: u128) -> TenantId {
    TenantId::from_uuid(Uuid::from_u128(n))
}

struct World {
    catalog: Arc<FakeOperatorCatalog>,
    directory: Arc<FakeTenantDirectory>,
    s0: Arc<FakeShardReports>,
    s1: Arc<FakeShardReports>,
    clock: Arc<FakeClock>,
    services: OperatorServices,
}

impl World {
    fn new() -> Self {
        let catalog = Arc::new(FakeOperatorCatalog::default());
        let directory = Arc::new(FakeTenantDirectory::new(Arc::new(FakeIds::default())));
        for (id, state) in [("s0", ShardState::Active), ("s1", ShardState::Draining)] {
            let mut registered = Shard::open(shard(id));
            registered.state = state;
            directory.add_shard(registered);
        }
        let (s0, s1) = (Arc::default(), Arc::default());
        let clock = Arc::new(FakeClock::default());
        let services = OperatorServices {
            catalog: catalog.clone(),
            directory: directory.clone(),
            shards: vec![served("s0", &s0), served("s1", &s1)],
            shard_timeout: API_SHARD_TIMEOUT,
            probe_timeout: Duration::from_secs(1),
            node: NodeInfo {
                version: "1.2.3".into(),
                roles: vec!["api".into()],
                started_at: clock.now(),
            },
            clock: clock.clone(),
            cache: AnswerCache::disabled(),
            limit: None,
        };
        Self {
            catalog,
            directory,
            s0,
            s1,
            clock,
            services,
        }
    }

    fn place(&self, n: u128, org: &str, on: &str, state: PlacementState) -> Placement {
        let placement = Placement {
            tenant: tid(n),
            org: OrgId::new(org),
            short_id: format!("{n:012}"),
            shard: shard(on),
            epoch: PlacementEpoch(1),
            state,
        };
        self.catalog.put_placement(placement.clone());
        self.directory.put_placement(placement.clone());
        placement
    }

    fn reports(&self, on: &str) -> &FakeShardReports {
        if on == "s0" { &self.s0 } else { &self.s1 }
    }

    fn usage(&self, n: u128, org: &str, on: &str, bytes: u64) {
        self.reports(on).put_usage(TenantUsage {
            tenant: tid(n),
            org: OrgId::new(org),
            residency: Residency::Active,
            blobs: 1,
            bytes,
            quota_bytes: Some(1000),
            quota: crate::tenancy::reports::QuotaFigures::default(),
        });
    }
}

fn served(id: &str, reports: &Arc<FakeShardReports>) -> OperatorShard {
    OperatorShard {
        id: shard(id),
        reports: reports.clone(),
        probe: None,
    }
}

fn op() -> OperatorContext {
    OperatorContext::trusted_host("cli:test")
}

fn online_move(id: u128, of: TenantId, step: MoveStep) -> TenantMove {
    let at = time::macros::datetime!(2026-12-04 10:00 UTC);
    TenantMove {
        id: MoveId(Uuid::from_u128(id)),
        tenant: of,
        from: shard("s0"),
        to: shard("s1"),
        from_epoch: PlacementEpoch(1),
        mode: MoveMode::Online,
        verify_mode: VerifyMode::Incremental,
        step,
        force: false,
        estimate_seconds: Some(3),
        fenced_at: None,
        verification: None,
        replication: None,
        fence_attempts: 0,
        error: None,
        abort_requested: false,
        lease_owner: None,
        started_by: "cli:ops".into(),
        started_at: at + time::Duration::minutes(i64::try_from(id).unwrap()),
        step_started_at: at,
        run_after: None,
        finished_at: None,
    }
}

// --- authorization --------------------------------------------------------------------------

fn request(scopes: &[Scope], install: bool) -> RequestContext {
    RequestContext {
        tenant: tid(1),
        subject: SubjectId::new("op"),
        roles: BTreeSet::from([Role::Admin]),
        permissions: Permission::ALL.into_iter().collect(),
        install_permissions: if install {
            BTreeSet::from([InstallPermission::OperatorRead])
        } else {
            BTreeSet::new()
        },
        scopes: scopes.iter().copied().collect(),
        request_id: Some("r-1".into()),
    }
}

#[test]
fn an_operator_needs_the_admin_scope_then_the_install_permission() {
    let err = OperatorContext::authorize(&request(&[Scope::Read, Scope::Write], true)).unwrap_err();
    assert_eq!(err.code(), ErrorCode::InsufficientScope);
    let err = OperatorContext::authorize(&request(&[Scope::Admin], false)).unwrap_err();
    assert_eq!(
        err.code(),
        ErrorCode::Forbidden,
        "a tenant admin with every permission"
    );
    let op = OperatorContext::authorize(&request(&[Scope::Admin], true)).unwrap();
    assert_eq!((op.subject(), op.request_id()), ("op", Some("r-1")));
}

#[tokio::test]
async fn the_request_limit_is_per_subject() {
    let mut world = World::new();
    world.services.limit = Some(OperatorLimit {
        limiter: Arc::new(FakeRateLimiter::new(world.clock.clone())),
        rate: Rate::per_minute(1),
    });
    let s = &world.services;
    s.admit(&op()).await.unwrap();
    let err = s.admit(&op()).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::RateLimited);
    assert!(err.retry_after().is_some());
    s.admit(&OperatorContext::trusted_host("other"))
        .await
        .unwrap();
}

/// A request limiter whose store does not answer, as an unreachable catalog would.
#[derive(Debug)]
struct DownLimiter;

#[async_trait::async_trait]
impl crate::ports::rate_limiter::RateLimiter for DownLimiter {
    async fn acquire(&self, _: &RateKey, _: Rate) -> Result<Result<(), Duration>, AppError> {
        Err(AppError::unavailable("the catalog did not answer"))
    }

    async fn check(&self, _: &RateKey, _: Rate) -> Result<Result<(), Duration>, AppError> {
        Err(AppError::unavailable("the catalog did not answer"))
    }

    async fn release(&self, _: &RateKey, _: Rate) -> Result<(), AppError> {
        Err(AppError::unavailable("the catalog did not answer"))
    }
}

#[tokio::test]
async fn a_limiter_that_does_not_answer_is_503_with_retry_after() {
    let mut world = World::new();
    world.services.limit = Some(OperatorLimit {
        limiter: Arc::new(DownLimiter),
        rate: Rate::per_minute(1),
    });
    let err = world.services.admit(&op()).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    assert_eq!(err.retry_after(), Some(RETRY_AFTER));
}

// --- overview and shards --------------------------------------------------------------------

#[tokio::test]
async fn the_overview_counts_shards_tenants_moves_and_sums_the_reports() {
    let world = World::new();
    world.place(1, "acme", "s0", PlacementState::Active);
    world.place(2, "beta", "s1", PlacementState::Moving);
    world.usage(1, "acme", "s0", 10);
    world.usage(2, "beta", "s1", 32);
    world.s0.put_jobs(JobBacklog {
        kind: "blob.gc".into(),
        queued: 2,
        running: 1,
        dead: 3,
        oldest_due_seconds: Some(40),
    });
    world.s1.put_audit(audit(2, Some("failed")));
    world.s0.put_audit(audit(1, None));
    world
        .catalog
        .put_move(online_move(1, tid(2), MoveStep::CatchingUp));
    let o = overview(&world.services, &op()).await.unwrap();
    assert_eq!((o.shards.active, o.shards.draining), (1, 1));
    assert_eq!((o.tenants.active, o.tenants.moving), (1, 1));
    assert_eq!(o.moves.unfinished, 1);
    assert_eq!(o.moves.by_step[&MoveStep::CatchingUp], 1);
    assert_eq!((o.jobs.queued, o.jobs.dead), (2, 3));
    assert_eq!(o.jobs.oldest_due_seconds, Some(40));
    assert_eq!((o.audit.failed, o.audit.never_verified), (1, 1));
    assert_eq!((o.usage.bytes, o.usage.quota_bytes), (42, 2000));
    assert_eq!(o.node.version, "1.2.3");
    assert_eq!(o.shards_failed.len(), 0);
}

fn audit(n: u128, status: Option<&str>) -> AuditState {
    AuditState {
        tenant: tid(n),
        org: OrgId::new("org"),
        head_seq: Some(9),
        verified_seq: 4,
        verified_at: None,
        status: status.map(str::to_owned),
        failed_seq: None,
        failure_reason: Some(MARKER.into()),
    }
}

#[tokio::test(start_paused = true)]
async fn a_failing_and_a_hanging_shard_are_named_and_never_counted_as_zero() {
    let world = World::new();
    world.usage(1, "acme", "s0", 10);
    world.usage(2, "beta", "s1", 32);
    world.s1.set_mode(ShardMode::Hang);
    let report = usage(&world.services, &op(), 20).await.unwrap();
    assert_eq!(report.shards.len(), 1);
    assert_eq!(report.shards[0].shard, shard("s0"));
    assert_eq!(report.shards_failed.len(), 1);
    assert_eq!(report.shards_failed[0].shard, shard("s1"));
    assert_eq!(report.shards_failed[0].reason, "no answer within 5 s");

    world.s1.set_mode(ShardMode::Fail);
    let o = overview(&world.services, &op()).await.unwrap();
    assert_eq!(o.usage.bytes, 10, "s1's bytes are left out, not counted");
    assert_eq!(o.shards_failed.len(), 1);
    assert!(o.shards_failed[0].reason.starts_with("unavailable"));
}

#[tokio::test]
async fn a_registered_shard_this_node_does_not_serve_is_failed() {
    let world = World::new();
    world.directory.add_shard(Shard::open(shard("s2")));
    let mut retired = Shard::open(shard("s3"));
    retired.state = ShardState::Retired;
    world.directory.add_shard(retired);
    let report = jobs(&world.services, &op()).await.unwrap();
    let failed: Vec<&str> = report
        .shards_failed
        .iter()
        .map(|f| f.shard.as_str())
        .collect();
    assert_eq!(failed, ["s2"], "a retired shard holds no tenants");
}

#[tokio::test]
async fn shards_list_state_intake_weight_tenants_and_readiness() {
    let world = World::new();
    world.place(1, "acme", "s0", PlacementState::Active);
    world.place(2, "beta", "s0", PlacementState::Active);
    let list = shards(&world.services, &op()).await.unwrap();
    let s0 = &list.shards[0];
    assert_eq!((s0.id.as_str(), s0.tenants, s0.ready), ("s0", 2, None));
    assert_eq!(list.shards[1].state, ShardState::Draining);
    assert_eq!(list.shards[1].tenants, 0);
}

/// A shard probe that succeeds, fails with a message, or never answers.
#[derive(Debug)]
enum Probe {
    Ok,
    Fails,
    Hangs,
}

#[async_trait::async_trait]
impl crate::ports::health::HealthProbe for Probe {
    fn name(&self) -> &'static str {
        "shard"
    }

    async fn check(&self) -> Result<(), crate::ports::health::ProbeError> {
        match self {
            Probe::Ok => Ok(()),
            Probe::Fails => Err(crate::ports::health::ProbeError(format!(
                "connection to db-{MARKER}:5432 as user secret-user refused"
            ))),
            Probe::Hangs => std::future::pending().await,
        }
    }
}

/// s0 answers its probe, s1's probe fails, s2's hangs past `probe_timeout`, and s3 is served
/// without a probe.
fn probed_world() -> World {
    let mut world = World::new();
    for id in ["s2", "s3"] {
        world.directory.add_shard(Shard::open(shard(id)));
    }
    let probes = [
        Some(Probe::Ok),
        Some(Probe::Fails),
        Some(Probe::Hangs),
        None,
    ];
    world.services.shards = ["s0", "s1", "s2", "s3"]
        .into_iter()
        .zip(probes)
        .map(|(id, probe)| OperatorShard {
            id: shard(id),
            reports: Arc::new(FakeShardReports::default()),
            probe: probe.map(|p| Arc::new(p) as Arc<dyn crate::ports::health::HealthProbe>),
        })
        .collect();
    world
}

#[tokio::test(start_paused = true)]
async fn an_unready_shard_is_listed_not_ready_with_a_reason_code() {
    let world = probed_world();
    let list = shards(&world.services, &op()).await.unwrap();
    let readiness: Vec<(&str, Option<bool>, Option<&str>)> = list
        .shards
        .iter()
        .map(|r| (r.id.as_str(), r.ready, r.reason.as_deref()))
        .collect();
    assert_eq!(
        readiness,
        [
            ("s0", Some(true), None),
            ("s1", Some(false), Some("probe_failed")),
            ("s2", Some(false), Some("probe_timeout")),
            ("s3", None, None),
        ]
    );
    let shown = format!("{list:?}");
    assert!(
        !shown.contains("secret-user") && !shown.contains(MARKER),
        "the probe's message stays in the logs: {shown}"
    );
}

#[tokio::test(start_paused = true)]
async fn the_overview_counts_ready_and_unready_shards() {
    let world = probed_world();
    let answer = overview(&world.services, &op()).await.unwrap();
    assert_eq!(
        (answer.shards.ready, answer.shards.unready),
        (1, 2),
        "an unprobed shard is neither"
    );
}

#[tokio::test]
async fn a_catalog_that_does_not_answer_is_503_with_retry_after() {
    let world = World::new();
    world.catalog.set_unavailable(true);
    for err in [
        shards(&world.services, &op()).await.unwrap_err(),
        overview(&world.services, &op()).await.unwrap_err(),
        tenants(
            &world.services,
            &op(),
            &PlacementFilter::default(),
            &PageRequest::first(10),
        )
        .await
        .unwrap_err(),
    ] {
        assert_eq!(err.code(), ErrorCode::Unavailable);
        assert!(err.retry_after().is_some());
    }
}

// --- tenants --------------------------------------------------------------------------------

#[tokio::test]
async fn tenants_page_through_every_tenant_exactly_once() {
    let world = World::new();
    for n in 0..250u128 {
        world.place(n + 1, &format!("org{n:03}"), "s0", PlacementState::Active);
    }
    let mut seen = Vec::new();
    let mut page = PageRequest::first(100);
    let mut pages = 0;
    loop {
        let found = tenants(&world.services, &op(), &PlacementFilter::default(), &page)
            .await
            .unwrap();
        pages += 1;
        seen.extend(found.tenants.into_iter().map(|t| t.tenant));
        match found.next {
            Some(next) => page = PageRequest::after(next, 100),
            None => break,
        }
    }
    assert_eq!(pages, 3);
    let distinct: BTreeSet<_> = seen.iter().collect();
    assert_eq!((seen.len(), distinct.len()), (250, 250));
}

#[tokio::test]
async fn tenants_filter_and_show_sizes_and_routing_key_counts_only() {
    let world = World::new();
    world.place(1, "acme", "s0", PlacementState::Active);
    world.place(2, "beta", "s1", PlacementState::Active);
    world.usage(1, "acme", "s0", 10);
    world.catalog.put_route(RouteKey {
        kind: RoutingKeyKind::SiteSlug,
        key: MARKER.into(),
        tenant: tid(1),
    });
    world.s1.set_mode(ShardMode::Fail);
    let all = tenants(
        &world.services,
        &op(),
        &PlacementFilter::default(),
        &PageRequest::first(10),
    )
    .await
    .unwrap();
    assert_eq!(all.tenants[0].routes.site_slug, 1);
    assert_eq!(all.tenants[0].size.as_ref().unwrap().bytes, 10);
    assert_eq!(
        all.tenants[1].size, None,
        "its shard failed: unavailable, not zero"
    );
    assert_eq!(all.shards_failed[0].shard, shard("s1"));
    let only_s1 = PlacementFilter {
        shard: Some(shard("s1")),
        state: None,
    };
    let filtered = tenants(&world.services, &op(), &only_s1, &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(filtered.tenants.len(), 1);
    assert_eq!(filtered.tenants[0].org.as_str(), "beta");
}

#[tokio::test]
async fn a_tenant_shows_its_audit_state_and_moves_and_an_unknown_one_is_404() {
    let world = World::new();
    world.place(1, "acme", "s0", PlacementState::Active);
    world.s0.put_audit(audit(1, Some("ok")));
    world
        .catalog
        .put_move(online_move(1, tid(1), MoveStep::Done));
    world
        .catalog
        .put_move(online_move(2, tid(1), MoveStep::Syncing));
    let detail = tenant_detail(&world, "acme").await.unwrap();
    assert_eq!(detail.audit.unwrap().status.as_deref(), Some("ok"));
    let steps: Vec<MoveStep> = detail.moves.iter().map(|m| m.step).collect();
    assert_eq!(steps, [MoveStep::Syncing, MoveStep::Done], "newest first");
    assert_eq!(detail.moves[0].org.as_ref().unwrap().as_str(), "acme");
    let err = tenant_detail(&world, "nobody").await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

async fn tenant_detail(world: &World, org: &str) -> Result<types::TenantDetail, AppError> {
    tenant(&world.services, &op(), &OrgId::new(org)).await
}

// --- moves ----------------------------------------------------------------------------------

#[tokio::test]
async fn moves_carry_their_mode_sequence_and_the_current_index() {
    let world = World::new();
    world.place(1, "acme", "s0", PlacementState::Moving);
    world
        .catalog
        .put_move(online_move(1, tid(1), MoveStep::CatchingUp));
    let mut aborted = online_move(2, tid(1), MoveStep::Aborted);
    aborted.mode = MoveMode::Fenced;
    aborted.error = Some("x".repeat(1000));
    world.catalog.put_move(aborted);
    let unfinished = moves(
        &world.services,
        &op(),
        MoveListing::Unfinished,
        &PageRequest::first(10),
    )
    .await
    .unwrap();
    assert_eq!(unfinished.moves.len(), 1);
    let m = &unfinished.moves[0];
    assert_eq!(m.steps, MoveStep::sequence(MoveMode::Online));
    assert_eq!(m.step_index, Some(3));
    let finished = moves(
        &world.services,
        &op(),
        MoveListing::Finished,
        &PageRequest::first(10),
    )
    .await
    .unwrap();
    let m = &finished.moves[0];
    assert_eq!((m.step, m.step_index), (MoveStep::Aborted, None));
    assert_eq!(m.steps, MoveStep::sequence(MoveMode::Fenced));
    assert_eq!(m.error.as_ref().unwrap().chars().count(), MAX_REASON_CHARS);
}

#[tokio::test]
async fn a_move_detail_reduces_the_raw_records() {
    let world = World::new();
    world.place(1, "acme", "s0", PlacementState::Moving);
    let mut m = online_move(1, tid(1), MoveStep::PostVerifying);
    m.lease_owner = Some(format!("node-{MARKER}"));
    m.verification = Some(json!({
        "tables": [
            {"table": "nodes", "matches": true, "digest": MARKER},
            {"table": "blobs", "matches": false},
        ],
    }));
    m.replication = Some(json!({
        "name": MARKER,
        "sync_restarts": 2,
        "pass1": {"chunks": 17, "after": {"id": MARKER}},
    }));
    world.catalog.put_move(m);
    let detail = move_detail(&world.services, &op(), MoveId(Uuid::from_u128(1)))
        .await
        .unwrap();
    assert!(detail.lease_held);
    let verification = detail.verification.unwrap();
    assert_eq!(
        (verification.tables_checked, verification.tables_differing),
        (2, 1)
    );
    assert_eq!(
        (detail.sync_restarts, detail.pass1_chunks),
        (Some(2), Some(17))
    );
    assert!(!format!("{detail:?}").contains(MARKER));
    let unknown = move_detail(&world.services, &op(), MoveId(Uuid::from_u128(9))).await;
    assert_eq!(unknown.unwrap_err().code(), ErrorCode::NotFound);
}

// --- K14: no tenant content -----------------------------------------------------------------

/// Every port field that can hold tenant content holds the marker; no answer shows it.
#[tokio::test]
async fn seeded_tenant_content_never_appears_in_an_answer() {
    let world = World::new();
    world.place(1, "acme", "s0", PlacementState::Active);
    world.usage(1, "acme", "s0", 10);
    world.s0.put_audit(audit(1, Some("failed")));
    for kind in RoutingKeyKind::ALL {
        world.catalog.put_route(RouteKey {
            kind: *kind,
            key: MARKER.into(),
            tenant: tid(1),
        });
    }
    let mut m = online_move(1, tid(1), MoveStep::Verifying);
    m.lease_owner = Some(MARKER.into());
    m.verification = Some(json!({"tables": [{"table": MARKER, "matches": true}]}));
    m.replication = Some(json!({"name": MARKER, "pass1": {"after": MARKER}}));
    world.catalog.put_move(m);
    let s = &world.services;
    let page = PageRequest::first(10);
    let answers = [
        format!("{:?}", overview(s, &op()).await.unwrap()),
        format!("{:?}", shards(s, &op()).await.unwrap()),
        format!(
            "{:?}",
            tenants(s, &op(), &PlacementFilter::default(), &page)
                .await
                .unwrap()
        ),
        format!("{:?}", tenant(s, &op(), &OrgId::new("acme")).await.unwrap()),
        format!(
            "{:?}",
            moves(s, &op(), MoveListing::All, &page).await.unwrap()
        ),
        format!(
            "{:?}",
            move_detail(s, &op(), MoveId(Uuid::from_u128(1)))
                .await
                .unwrap()
        ),
        format!("{:?}", usage(s, &op(), 20).await.unwrap()),
        format!("{:?}", jobs(s, &op()).await.unwrap()),
    ];
    for answer in answers {
        assert!(!answer.contains(MARKER), "{answer}");
    }
}

// --- the cache ------------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn two_concurrent_overviews_ask_each_shard_once() {
    let mut world = World::new();
    world.services.cache = AnswerCache::new(Duration::from_secs(5));
    let s = &world.services;
    let caller = op();
    let (a, b) = futures::join!(overview(s, &caller), overview(s, &caller));
    assert_eq!(a.unwrap(), b.unwrap());
    assert_eq!(
        world.s0.calls(),
        3,
        "one fan-out: jobs, audit and usage once each"
    );
    overview(s, &op()).await.unwrap();
    assert_eq!(world.s0.calls(), 3, "served from the cache");
    tokio::time::advance(Duration::from_secs(6)).await;
    overview(s, &op()).await.unwrap();
    assert_eq!(world.s0.calls(), 6);
}

// Quotas and usage metering (task 4.9).

fn day(d: u8) -> time::Date {
    time::Date::from_calendar_date(2026, time::Month::December, d).unwrap()
}

fn snapshot(n: u128, org: &str, d: u8, logical: u64) -> crate::tenancy::reports::UsageSnapshotRow {
    crate::tenancy::reports::UsageSnapshotRow {
        tenant: tid(n),
        org: OrgId::new(org),
        day: day(d),
        logical_bytes: logical,
        peak_bytes: logical + 5,
        reserved_bytes: 1,
        physical_bytes: logical / 2,
        versions: 3,
        plan: Some(rustdrive_domain::PlanName::parse("pro").unwrap()),
        limit_bytes: Some(1000),
        taken_at: time::macros::datetime!(2026-12-15 00:05 UTC),
    }
}

#[tokio::test]
async fn tenant_answers_carry_logical_bytes_plan_and_level_next_to_the_physical_ones() {
    use rustdrive_domain::{Level, PlanName, PlanStatus};
    let world = World::new();
    world.place(1, "acme", "s0", PlacementState::Active);
    world.s0.put_usage(TenantUsage {
        tenant: tid(1),
        org: OrgId::new("acme"),
        residency: Residency::Active,
        blobs: 1,
        bytes: 250,
        quota_bytes: Some(1000),
        quota: crate::tenancy::reports::QuotaFigures {
            logical_bytes: 400,
            plan: Some(PlanName::parse("pro").unwrap()),
            plan_status: Some(PlanStatus::Operator),
            level: Level::NONE,
        },
    });
    let detail = tenant(&world.services, &op(), &OrgId::new("acme"))
        .await
        .unwrap();
    let size = detail.size.unwrap();
    assert_eq!((size.bytes, size.quota.logical_bytes), (250, 400));
    assert_eq!(size.quota_bytes, Some(1000));
    assert_eq!(size.quota.plan_status, Some(PlanStatus::Operator));
    let report = usage(&world.services, &op(), 20).await.unwrap();
    assert_eq!(report.top[0].quota.logical_bytes, 400);
    assert_eq!(report.top[0].quota.plan.as_ref().unwrap().as_str(), "pro");
}

#[tokio::test(start_paused = true)]
async fn snapshots_page_by_tenant_and_name_a_shard_that_does_not_answer() {
    let world = World::new();
    world
        .clock
        .set(time::macros::datetime!(2026-12-15 09:00 UTC));
    world.place(1, "acme", "s0", PlacementState::Active);
    world.place(2, "beta", "s1", PlacementState::Active);
    world.place(3, "core", "s0", PlacementState::Active);
    for d in [13, 14] {
        world.s0.put_snapshot(snapshot(1, "acme", d, 70));
        world.s1.put_snapshot(snapshot(2, "beta", d, 40));
        world.s0.put_snapshot(snapshot(3, "core", d, 10));
    }
    world.s0.put_snapshot(snapshot(1, "acme", 1, 9));
    let all = SnapshotQuery {
        org: None,
        from: Some(day(13)),
        to: None,
    };
    let first = usage_snapshots(&world.services, &op(), &all, &PageRequest::first(2))
        .await
        .unwrap();
    let orgs: Vec<_> = first.rows.iter().map(|r| (r.org.as_str(), r.day)).collect();
    assert_eq!(
        orgs,
        [
            ("acme", day(13)),
            ("acme", day(14)),
            ("beta", day(13)),
            ("beta", day(14))
        ]
    );
    assert_eq!(first.rows[0].physical_bytes, 35);
    assert_eq!(first.rows[0].shard, shard("s0"));
    let next = PageRequest::after(first.next.unwrap(), 2);
    let second = usage_snapshots(&world.services, &op(), &all, &next)
        .await
        .unwrap();
    assert_eq!(second.rows.len(), 2);
    assert!(second.next.is_none());

    world.s1.set_mode(ShardMode::Hang);
    let partial = usage_snapshots(&world.services, &op(), &all, &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(partial.rows.len(), 4, "acme's and core's days");
    assert_eq!(partial.shards_failed.len(), 1);
    assert_eq!(partial.shards_failed[0].shard, shard("s1"));
}

#[tokio::test]
async fn snapshots_of_one_organization_default_to_thirty_days_and_refuse_bad_ranges() {
    let world = World::new();
    world
        .clock
        .set(time::macros::datetime!(2026-12-15 09:00 UTC));
    world.place(1, "acme", "s0", PlacementState::Active);
    world.s0.put_snapshot(snapshot(1, "acme", 14, 70));
    world.s0.put_snapshot(snapshot(1, "acme", 15, 75));
    let one = SnapshotQuery {
        org: Some(OrgId::new("acme")),
        from: None,
        to: None,
    };
    let page = usage_snapshots(&world.services, &op(), &one, &PageRequest::first(20))
        .await
        .unwrap();
    assert_eq!(
        page.rows.len(),
        1,
        "up to yesterday: today has no snapshot yet"
    );
    assert!(world.s1.calls() == 0, "only the tenant's shard is asked");

    let unknown = SnapshotQuery {
        org: Some(OrgId::new("nobody")),
        ..one.clone()
    };
    let err = usage_snapshots(&world.services, &op(), &unknown, &PageRequest::first(20))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);

    for (from, to) in [
        (day(14), day(13)),
        (day(1) - time::Duration::days(400), day(1)),
    ] {
        let bad = SnapshotQuery {
            org: None,
            from: Some(from),
            to: Some(to),
        };
        let err = usage_snapshots(&world.services, &op(), &bad, &PageRequest::first(20))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest);
    }
    let today = day(15);
    assert_eq!(
        snapshot_range(&one, today).unwrap(),
        (day(14) - time::Duration::days(29), day(14))
    );
}
