//! The operator area over HTTP against the in-process `/v1` router with the operator API on,
//! over the application's operator fakes: two shards, one of which fails, an online move with
//! its verification, usage and job rows. Also the API off (404), a tenant admin (403) and a
//! failing catalog (503): none of them is shown as allowed or empty.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use rustdrive_application::fakes::tenant_directory::FakeTenantDirectory;
use rustdrive_application::fakes::{
    FakeAuthenticator, FakeClock, FakeIds, FakeOperatorCatalog, FakeShardReports, FakeWorld,
    ShardMode,
};
use rustdrive_application::operator::{AnswerCache, NodeInfo, OperatorServices, OperatorShard};
use rustdrive_application::ports::Clock;
use rustdrive_application::ports::tenant_moves::{MoveId, TenantMove};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::tenancy::reports::{JobBacklog as ApiBacklog, TenantUsage};
use rustdrive_domain::shard::{
    MoveMode, MoveStep, Placement, PlacementEpoch, PlacementState, Residency, Shard, ShardId,
    VerifyMode,
};
use rustdrive_domain::{InstallPermission, OrgId, TenantId};
use rustdrive_http::{ApiState, AppState, PageTokens, router_with_operator};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::remote::RemoteError;
use crate::remote::http::HttpRemote;
use crate::remote::http::test_server::{self, signed_in};
use crate::remote::operator::OperatorRemote as _;
use crate::remote::operator::types::{MoveFilter, MoveQuery, TenantQuery};

const OPERATOR: &str = "operator-token";
const TENANT_ADMIN: &str = "tenant-admin-token";

fn shard(id: &str) -> ShardId {
    ShardId::parse(id).unwrap()
}

fn tenant(n: u128) -> TenantId {
    TenantId::from_uuid(Uuid::from_u128(n))
}

/// The install: tenants 1 to 3 on `s0`, tenant 4 on `s1`, which fails every report.
struct Install {
    catalog: Arc<FakeOperatorCatalog>,
    directory: Arc<FakeTenantDirectory>,
    s0: Arc<FakeShardReports>,
    s1: Arc<FakeShardReports>,
}

impl Install {
    fn new() -> Self {
        let install = Self {
            catalog: Arc::new(FakeOperatorCatalog::default()),
            directory: Arc::new(FakeTenantDirectory::new(Arc::new(FakeIds::default()))),
            s0: Arc::new(FakeShardReports::default()),
            s1: Arc::new(FakeShardReports::default()),
        };
        install.s1.set_mode(ShardMode::Fail);
        for id in ["s0", "s1"] {
            install.directory.add_shard(Shard::open(shard(id)));
        }
        for n in 1..=4 {
            install.place(n, if n == 4 { "s1" } else { "s0" });
        }
        install
    }

    fn place(&self, n: u128, on: &str) {
        let placement = Placement {
            tenant: tenant(n),
            org: OrgId::new(format!("org{n}")),
            short_id: format!("{n:012}"),
            shard: shard(on),
            epoch: PlacementEpoch(1),
            state: PlacementState::Active,
        };
        self.catalog.put_placement(placement.clone());
        self.directory.put_placement(placement);
        self.s0.put_usage(TenantUsage {
            tenant: tenant(n),
            org: OrgId::new(format!("org{n}")),
            residency: Residency::Active,
            blobs: 2,
            bytes: 1_000 * u64::try_from(n).unwrap(),
            quota_bytes: None,
            quota: rustdrive_application::tenancy::reports::QuotaFigures::default(),
        });
    }

    fn services(&self) -> Arc<OperatorServices> {
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
        let reports = |id: &str, reports: &Arc<FakeShardReports>| OperatorShard {
            id: shard(id),
            reports: reports.clone(),
            probe: None,
        };
        Arc::new(OperatorServices {
            catalog: self.catalog.clone(),
            directory: self.directory.clone(),
            shards: vec![reports("s0", &self.s0), reports("s1", &self.s1)],
            shard_timeout: Duration::from_secs(5),
            probe_timeout: Duration::from_secs(1),
            node: NodeInfo {
                version: "test".into(),
                roles: vec!["api".into()],
                started_at: clock.now(),
            },
            clock,
            cache: AnswerCache::disabled(),
            limit: None,
        })
    }

    /// Serves the router with the operator API on; returns an operator's and a tenant admin's
    /// remotes and the directories their sessions live in.
    async fn serve(&self) -> ((HttpRemote, HttpRemote), Vec<tempfile::TempDir>) {
        let world = FakeWorld::new();
        let auth = FakeAuthenticator::default();
        let mut operator = world.admin_ctx("op");
        operator.install_permissions = BTreeSet::from([InstallPermission::OperatorRead]);
        auth.insert(OPERATOR, operator);
        auth.insert(TENANT_ADMIN, world.admin_ctx("root"));
        let state = AppState {
            auth: Arc::new(auth),
            router: Arc::new(TenantRouter::single(world.services)),
        };
        let health = ApiState {
            probes: Vec::new(),
            draining: Arc::new(AtomicBool::new(false)),
            probe_timeout: Duration::from_secs(1),
        };
        let services = Some(self.services());
        let app = router_with_operator(health, state, PageTokens::ephemeral(), services);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (operator, a) = signed_in(base.clone(), OPERATOR);
        let (admin, b) = signed_in(base, TENANT_ADMIN);
        ((operator, admin), vec![a, b])
    }
}

/// An online move of tenant 1 from `s0` to `s1`, catching up, with a verification on record.
fn catching_up() -> TenantMove {
    let at = OffsetDateTime::UNIX_EPOCH;
    TenantMove {
        id: MoveId(Uuid::from_u128(7)),
        tenant: tenant(1),
        from: shard("s0"),
        to: shard("s1"),
        from_epoch: PlacementEpoch(1),
        mode: MoveMode::Online,
        verify_mode: VerifyMode::Incremental,
        step: MoveStep::CatchingUp,
        force: false,
        estimate_seconds: Some(30),
        fenced_at: None,
        verification: Some(serde_json::json!({"tables": [
            {"table": "nodes", "matches": true},
            {"table": "versions", "matches": false},
        ]})),
        replication: Some(serde_json::json!({"sync_restarts": 2, "pass1": {"chunks": 17}})),
        fence_attempts: 0,
        error: None,
        abort_requested: false,
        lease_owner: Some("node-a".into()),
        started_by: "cli:ops".into(),
        started_at: at,
        step_started_at: at,
        run_after: None,
        finished_at: None,
    }
}

#[tokio::test]
async fn the_overview_and_shards_name_the_failed_shard() {
    let install = Install::new();
    let ((remote, _), _dirs) = install.serve().await;
    let overview = remote.overview().await.unwrap();
    assert_eq!(overview.tenants.active, 4);
    assert_eq!(overview.shards.active, 2);
    let failed: Vec<&str> = overview
        .shards_failed
        .iter()
        .map(|f| f.shard.as_str())
        .collect();
    assert_eq!(failed, ["s1"]);
    assert_eq!(overview.node.version, "test");

    let shards = remote.shards().await.unwrap();
    let tenants: Vec<(&str, u64)> = shards
        .shards
        .iter()
        .map(|s| (s.id.as_str(), s.tenants))
        .collect();
    assert_eq!(tenants, [("s0", 3), ("s1", 1)]);
}

#[tokio::test]
async fn tenants_page_filter_and_show_unknown_sizes_as_unknown() {
    let install = Install::new();
    let ((remote, _), _dirs) = install.serve().await;
    let mut query = TenantQuery {
        shard: None,
        state: None,
        page_size: 3,
        page_token: None,
    };
    let first = remote.tenants(&query).await.unwrap();
    assert_eq!(first.tenants.len(), 3);
    query.page_token = first.next_page_token.clone();
    assert!(
        query.page_token.is_some(),
        "a fourth tenant is on the next page"
    );
    let second = remote.tenants(&query).await.unwrap();
    let on_s1 = &second.tenants[0];
    assert_eq!((on_s1.org_id.as_str(), on_s1.bytes), ("org4", None));
    assert_eq!(second.shards_failed[0].shard, "s1");

    let only_s1 = TenantQuery {
        shard: Some("s1".into()),
        state: Some("active".into()),
        page_size: 50,
        page_token: None,
    };
    let page = remote.tenants(&only_s1).await.unwrap();
    let orgs: Vec<&str> = page.tenants.iter().map(|t| t.org_id.as_str()).collect();
    assert_eq!(orgs, ["org4"]);

    let detail = remote.tenant("org2").await.unwrap();
    assert_eq!(detail.short_id, "000000000002");
    assert_eq!(
        remote.tenant("no such org").await,
        Err(RemoteError::NotFound)
    );
}

#[tokio::test]
async fn a_move_carries_the_servers_steps_and_only_counts() {
    let install = Install::new();
    install.catalog.put_move(catching_up());
    let ((remote, _), _dirs) = install.serve().await;
    let query = MoveQuery {
        filter: MoveFilter::All,
        page_size: 50,
        page_token: None,
    };
    let page = remote.moves(&query).await.unwrap();
    let listed = &page.moves[0];
    let steps: Vec<&str> = MoveStep::sequence(MoveMode::Online)
        .iter()
        .map(|s| s.as_str())
        .collect();
    assert_eq!(listed.steps, steps);
    assert_eq!(
        listed.step_index,
        steps.iter().position(|s| *s == "catching_up")
    );
    assert_eq!((listed.from.as_str(), listed.to.as_str()), ("s0", "s1"));

    let detail = remote.move_detail(listed.id).await.unwrap();
    let verification = detail.verification.unwrap();
    assert_eq!(
        (verification.tables_checked, verification.tables_differing),
        (2, 1)
    );
    assert_eq!(
        (detail.sync_restarts, detail.pass1_chunks),
        (Some(2), Some(17))
    );
    assert_eq!(detail.started_by, "cli:ops");
    let missing = remote.move_detail(Uuid::from_u128(99)).await;
    assert_eq!(missing, Err(RemoteError::NotFound));
}

#[tokio::test]
async fn usage_and_jobs_leave_the_failed_shard_out_and_say_so() {
    let install = Install::new();
    install.s0.put_jobs(ApiBacklog {
        kind: "thumbnail".into(),
        queued: 4,
        running: 1,
        dead: 2,
        oldest_due_seconds: Some(75),
    });
    let ((remote, _), _dirs) = install.serve().await;
    let usage = remote.install_usage(10).await.unwrap();
    let s0 = usage.shards.iter().find(|s| s.shard == "s0").unwrap();
    assert!(s0.bytes > 0);
    assert!(usage.shards.iter().all(|s| s.shard != "s1"));
    assert_eq!(usage.shards_failed[0].shard, "s1");
    assert!(
        usage.top.iter().any(|t| t.org_id == "org3"),
        "{:?}",
        usage.top
    );

    let jobs = remote.job_backlog().await.unwrap();
    let row = &jobs.rows[0];
    assert_eq!((row.shard.as_str(), row.kind.as_str()), ("s0", "thumbnail"));
    assert_eq!((row.queued, row.dead), (4, 2));
    assert_eq!(row.oldest_due, Some(Duration::from_secs(75)));
    assert_eq!(jobs.shards_failed[0].shard, "s1");
}

#[tokio::test]
async fn a_tenant_admin_is_refused_and_a_failing_catalog_is_undetermined() {
    let install = Install::new();
    let ((operator, admin), _dirs) = install.serve().await;
    assert!(matches!(
        admin.overview().await,
        Err(RemoteError::Forbidden { .. })
    ));
    install.catalog.set_unavailable(true);
    assert!(matches!(
        operator.overview().await,
        Err(RemoteError::Unavailable { .. })
    ));
}

#[tokio::test]
async fn with_the_operator_api_off_every_call_is_not_found() {
    let (remote, _dir) = test_server::serve_as(test_server::ADMIN).await;
    assert_eq!(remote.overview().await, Err(RemoteError::NotFound));
    assert_eq!(remote.shards().await, Err(RemoteError::NotFound));
    assert_eq!(remote.job_backlog().await, Err(RemoteError::NotFound));
}
