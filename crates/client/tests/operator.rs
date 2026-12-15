//! The operator client methods against the real router with the operator API on, over the
//! application fakes: every answer parses into its typed DTO, pages follow `nextPageToken`, and
//! a tenant admin gets a typed 403.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use rustdrive_application::fakes::tenant_directory::FakeTenantDirectory;
use rustdrive_application::fakes::{
    FakeAuthenticator, FakeClock, FakeIds, FakeOperatorCatalog, FakeShardReports, FakeWorld,
};
use rustdrive_application::operator::{AnswerCache, NodeInfo, OperatorServices, OperatorShard};
use rustdrive_application::ports::Clock;
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_client::types::ErrorCode;
use rustdrive_client::types::operator::{
    OperatorMovesQuery, OperatorSnapshotsQuery, OperatorTenantsQuery, OperatorUsageQuery,
};
use rustdrive_client::{Client, Error};
use rustdrive_domain::shard::{Placement, PlacementEpoch, PlacementState, Shard, ShardId};
use rustdrive_domain::{InstallPermission, OrgId, TenantId};
use rustdrive_http::{ApiState, AppState, PageTokens, router_with_operator};
use uuid::Uuid;

async fn serve() -> String {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    let mut operator = world.admin_ctx("op");
    operator.install_permissions = BTreeSet::from([InstallPermission::OperatorRead]);
    auth.insert("operator", operator);
    auth.insert("tenant-admin", world.admin_ctx("root"));
    let s0 = ShardId::parse("s0").unwrap();
    let catalog = Arc::new(FakeOperatorCatalog::default());
    let directory = Arc::new(FakeTenantDirectory::new(Arc::new(FakeIds::default())));
    directory.add_shard(Shard::open(s0.clone()));
    for n in 1..=3u128 {
        let placement = Placement {
            tenant: TenantId::from_uuid(Uuid::from_u128(n)),
            org: OrgId::new(format!("org{n}")),
            short_id: format!("{n:012}"),
            shard: s0.clone(),
            epoch: PlacementEpoch(1),
            state: PlacementState::Active,
        };
        catalog.put_placement(placement.clone());
        directory.put_placement(placement);
    }
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let services = OperatorServices {
        catalog,
        directory,
        shards: vec![OperatorShard {
            id: s0,
            reports: Arc::new(FakeShardReports::default()),
            probe: None,
        }],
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
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services)),
    };
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let app = router_with_operator(
        health,
        state,
        PageTokens::ephemeral(),
        Some(Arc::new(services)),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn every_operator_answer_parses() {
    let base = serve().await;
    let c = Client::new(&base).unwrap().with_token("operator");
    let overview = c.operator_overview().await.unwrap();
    assert_eq!(overview.tenants.active, 3);
    assert_eq!(c.operator_shards().await.unwrap().shards[0].tenants, 3);
    let tenant = c.operator_tenant("org2").await.unwrap();
    assert_eq!(tenant.short_id, "000000000002");
    let moves = c
        .operator_moves(&OperatorMovesQuery::default())
        .await
        .unwrap();
    assert_eq!(moves.moves.len(), 0);
    let usage = c
        .operator_usage(&OperatorUsageQuery::default())
        .await
        .unwrap();
    assert_eq!(usage.shards_failed.len(), 0);
    let snapshots = c
        .operator_usage_snapshots(&OperatorSnapshotsQuery {
            org: Some("org1".into()),
            ..OperatorSnapshotsQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(snapshots.snapshots.len(), 0);
    assert!(snapshots.next_page_token.is_none());
    assert_eq!(c.operator_jobs().await.unwrap().rows.len(), 0);
    let missing = c.operator_move(Uuid::from_u128(9)).await.unwrap_err();
    assert!(matches!(missing, Error::Api(e) if e.problem.code == ErrorCode::NotFound));
}

#[tokio::test]
async fn tenant_pages_follow_the_token() {
    let base = serve().await;
    let c = Client::new(&base).unwrap().with_token("operator");
    let mut query = OperatorTenantsQuery {
        page_size: Some(2),
        ..OperatorTenantsQuery::default()
    };
    let mut orgs = Vec::new();
    loop {
        let page = c.operator_tenants(&query).await.unwrap();
        orgs.extend(page.tenants.into_iter().map(|t| t.org_id));
        match page.next_page_token {
            Some(token) => query.page_token = Some(token),
            None => break,
        }
    }
    assert_eq!(orgs, ["org1", "org2", "org3"]);
}

#[tokio::test]
async fn a_tenant_admin_gets_a_typed_403() {
    let base = serve().await;
    let c = Client::new(&base).unwrap().with_token("tenant-admin");
    let err = c.operator_overview().await.unwrap_err();
    assert!(matches!(err, Error::Api(e) if e.problem.code == ErrorCode::Forbidden));
}
