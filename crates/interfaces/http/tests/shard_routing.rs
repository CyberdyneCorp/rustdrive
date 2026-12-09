//! The router behind the `/v1` routes (phase 8, decision T4): an authenticated request runs on
//! the shard its tenant's placement names, a tenant whose shard is not reachable gets 503
//! `shard_unavailable` with `Retry-After`, and a public token the catalog does not know is the
//! 404 of an unknown token.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use rustdrive_application::fakes::tenant_directory::FakeTenantDirectory;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::tenancy::{ShardServices, TenantRouter};
use rustdrive_domain::shard::{Placement, PlacementEpoch, PlacementState, Shard, ShardId};
use rustdrive_domain::{OrgId, TenantId};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::Value;
use tower::ServiceExt;

const ALICE: &str = "alice-token";

struct TwoShards {
    s1: FakeWorld,
    directory: Arc<FakeTenantDirectory>,
    app: axum::Router,
}

fn shard(id: &str) -> ShardId {
    ShardId::parse(id).unwrap()
}

/// Shards `s0` and `s1`, each its own fake database, routed by a fake catalog. Both worlds
/// seed the same tenant ID, so only the routing decides which one a request reads.
fn two_shards() -> TwoShards {
    let (s0, s1) = (FakeWorld::new(), FakeWorld::new());
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, s1.ctx("alice"));
    let directory = Arc::new(FakeTenantDirectory::new(s0.ids.clone()));
    for id in ["s0", "s1"] {
        directory.add_shard(Shard::open(shard(id)));
    }
    let shards = [
        ShardServices::unbound(shard("s0"), s0.services.clone()),
        ShardServices::unbound(shard("s1"), s1.services.clone()),
    ];
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::new(shards, directory.clone())),
    };
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    TwoShards {
        s1,
        directory,
        app: router(health, state),
    }
}

fn place(directory: &FakeTenantDirectory, tenant: TenantId, on: &str) {
    directory.put_placement(Placement {
        tenant,
        org: OrgId::new("org-a"),
        short_id: rustdrive_domain::shard::short_id_for(tenant),
        shard: shard(on),
        epoch: PlacementEpoch::FIRST,
        state: PlacementState::Active,
    });
}

async fn get(
    app: &axum::Router,
    path: &str,
    token: Option<&str>,
) -> (StatusCode, Option<String>, Value) {
    let mut req = Request::builder().uri(path);
    if let Some(token) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let retry = res
        .headers()
        .get(header::RETRY_AFTER)
        .map(|v| v.to_str().unwrap().to_owned());
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        retry,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn a_request_runs_on_the_shard_of_its_tenants_placement() {
    let h = two_shards();
    let (drive, _) = h.s1.personal_drive("alice").await;
    place(&h.directory, h.s1.tenant(), "s1");
    let (status, _, body) = get(&h.app, "/v1/drives", Some(ALICE)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ids: Vec<&str> = body["drives"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [drive.id.to_string()], "only s1 holds the drive");
}

#[tokio::test]
async fn a_tenant_without_a_reachable_shard_gets_a_retryable_503() {
    let h = two_shards();
    // No placement yet: the router cannot pick a shard.
    let (status, retry, body) = get(&h.app, "/v1/drives", Some(ALICE)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "shard_unavailable");
    assert_eq!(retry.as_deref(), Some("5"));
    assert!(!body["detail"].as_str().unwrap().contains("s1"), "{body}");
    // Placed on a shard this node does not serve.
    h.directory.add_shard(Shard::open(shard("s9")));
    place(&h.directory, h.s1.tenant(), "s9");
    let (status, _, body) = get(&h.app, "/v1/drives", Some(ALICE)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "shard_unavailable");
}

#[tokio::test]
async fn a_share_link_the_catalog_does_not_know_is_not_found() {
    let h = two_shards();
    let token = "A".repeat(43);
    let (status, _, body) = get(&h.app, &format!("/v1/s/{token}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found");
}
