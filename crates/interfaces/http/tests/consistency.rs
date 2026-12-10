//! The `X-Rustdrive-Consistency` layer (phase 7, decision S7; phase 8, T10): a response whose
//! request committed carries the primary's WAL position on the tenant's placement
//! (`e{epoch}:{lsn}`), and a read runs at the consistency its token asks for. The database is
//! stood in for: a handler notes a commit as the Postgres adapter does, and the WAL position
//! comes from a stub.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::routing::get;
use http_body_util::BodyExt;
use rustdrive_application::consistency;
use rustdrive_application::ports::WalPositions;
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::{AppError, ReadConsistency, WalPosition};
use rustdrive_domain::shard::ShardId;
use rustdrive_http::consistency::{HEADER, ShardPositions, layer};
use tower::ServiceExt;

/// The primary's position, or a database that cannot answer.
#[derive(Debug)]
struct Positions(Option<u64>);

#[async_trait]
impl WalPositions for Positions {
    async fn current(&self) -> Result<WalPosition, AppError> {
        self.0
            .map(WalPosition::new)
            .ok_or_else(|| AppError::unavailable("the database is unavailable"))
    }
}

/// `positions` as the source of shard `s0`'s tokens, the shard of a router without a catalog.
fn on_s0(positions: Option<u64>) -> ShardPositions {
    let source: Arc<dyn WalPositions> = Arc::new(Positions(positions));
    ShardPositions::new([(ShardId::single(), source)])
}

/// The consistency the handler's reads would use, as text.
async fn seen() -> String {
    format!("{:?}", consistency::current())
}

/// A handler that writes: it commits, as `PgTx::commit` notes, then reads.
async fn wrote() -> (StatusCode, String) {
    consistency::note_commit();
    (StatusCode::CREATED, seen().await)
}

fn app(positions: Option<u64>) -> Router {
    let router = Router::new()
        .route("/read", get(seen).post(seen))
        .route("/write", get(wrote).post(wrote).delete(wrote));
    layer(router, Some(on_s0(positions)))
}

async fn send(
    app: Router,
    method: Method,
    path: &str,
    token: Option<&str>,
) -> (StatusCode, Option<String>, String) {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        request = request.header(HEADER, token);
    }
    let response = app
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let token = response
        .headers()
        .get(HEADER)
        .map(|v| v.to_str().unwrap().to_owned());
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, token, String::from_utf8(body.to_vec()).unwrap())
}

#[tokio::test]
async fn a_request_that_committed_gets_the_primary_position_whatever_its_method() {
    for method in [Method::POST, Method::DELETE, Method::GET] {
        let (status, token, _) = send(app(Some(0x16_B374_D848)), method, "/write", None).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(token.as_deref(), Some("e1:16/B374D848"));
    }
}

#[tokio::test]
async fn a_request_that_wrote_nothing_gets_no_token() {
    for method in [Method::GET, Method::POST] {
        let (_, token, _) = send(app(Some(7)), method, "/read", None).await;
        assert_eq!(token, None);
    }
}

#[tokio::test]
async fn reads_run_at_the_consistency_their_token_asks_for() {
    let cases = [
        (Method::GET, None, ReadConsistency::Eventual),
        (
            Method::GET,
            Some("1/A"),
            ReadConsistency::AtLeast(WalPosition::new(0x1_0000_000A)),
        ),
        (
            Method::GET,
            Some("not-a-position"),
            ReadConsistency::Primary,
        ),
        (Method::POST, Some("1/A"), ReadConsistency::Primary),
        (Method::POST, None, ReadConsistency::Primary),
    ];
    for (method, token, expected) in cases {
        let (_, _, body) = send(app(Some(1)), method.clone(), "/read", token).await;
        assert_eq!(body, format!("{expected:?}"), "{method} {token:?}");
    }
}

#[tokio::test]
async fn after_its_own_commit_a_request_reads_the_primary() {
    let (_, _, body) = send(app(Some(1)), Method::GET, "/write", Some("1/A")).await;
    assert_eq!(body, format!("{:?}", ReadConsistency::Primary));
}

#[tokio::test]
async fn without_a_replica_the_layer_is_not_mounted() {
    let router = Router::new().route("/write", get(wrote));
    let (_, token, body) = send(layer(router, None), Method::GET, "/write", Some("1/A")).await;
    assert_eq!(token, None);
    assert_eq!(body, format!("{:?}", ReadConsistency::Primary));
}

#[tokio::test]
async fn a_position_the_database_cannot_give_leaves_the_write_answer_unchanged() {
    let (status, token, _) = send(app(None), Method::POST, "/write", None).await;
    assert_eq!((status, token), (StatusCode::CREATED, None));
}

/// A handler that answers with primary state, as the change feed does.
async fn showed_primary_state() -> String {
    consistency::note_primary_read();
    seen().await
}

#[tokio::test]
async fn a_read_of_primary_state_gets_a_token_and_keeps_its_consistency() {
    let router = Router::new().route("/feed", get(showed_primary_state));
    let app = layer(router, Some(on_s0(Some(0x2A))));
    let (_, token, body) = send(app, Method::GET, "/feed", None).await;
    assert_eq!(token.as_deref(), Some("e1:0/2A"));
    assert_eq!(body, format!("{:?}", ReadConsistency::Eventual));
}

/// The change feed over a fake world, behind the layer, as the api role mounts it.
mod change_feed {
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use futures::StreamExt;
    use rustdrive_application::UnitOfWork;
    use rustdrive_application::fakes::{FakeAuthenticator, FakeEventBus, FakeWorld};
    use rustdrive_application::ports::EventBus;
    use rustdrive_domain::{EventKind, NewEvent, SubjectId};
    use rustdrive_http::watch::{WatchHub, WatchSettings};
    use rustdrive_http::{ApiState, AppState, PageTokens, router_with_page_tokens};

    use super::*;

    const ALICE: &str = "alice-token";

    struct Feed {
        world: FakeWorld,
        bus: Arc<FakeEventBus>,
        app: Router,
    }

    fn feed() -> Feed {
        let world = FakeWorld::new();
        let auth = FakeAuthenticator::default();
        auth.insert(ALICE, world.ctx("alice"));
        let health = ApiState {
            probes: Vec::new(),
            draining: Arc::new(AtomicBool::new(false)),
            probe_timeout: Duration::from_secs(1),
        };
        let state = AppState {
            auth: Arc::new(auth),
            router: Arc::new(TenantRouter::single(world.services.clone())),
        };
        let router = router_with_page_tokens(health, state, PageTokens::new(b"consistency-key"));
        let bus = Arc::new(FakeEventBus::default());
        let hub = WatchHub::new(bus.clone(), WatchSettings::default());
        let app = rustdrive_http::watch::layer(router, hub);
        let app = layer(app, Some(on_s0(Some(0x7))));
        Feed { world, bus, app }
    }

    impl Feed {
        async fn get(&self, path: &str) -> axum::response::Response {
            let request = Request::get(path)
                .header("authorization", format!("Bearer {ALICE}"))
                .body(Body::empty())
                .unwrap();
            self.app.clone().oneshot(request).await.unwrap()
        }

        /// Commits a change outside any request, as another client's write does.
        async fn change(&self) {
            let (_, root) = self.world.personal_drive("alice").await;
            let actor = Some(SubjectId::new("alice"));
            let event = NewEvent::new(self.world.tenant(), EventKind::FileRenamed, actor)
                .node(&root)
                .change("name", "old", "new");
            let mut tx = self.world.uow.begin().await.unwrap();
            let seq = tx.events().append(&event).await.unwrap();
            tx.commit().await.unwrap();
            self.bus.publish(seq).await.unwrap();
        }
    }

    fn token(response: &axum::response::Response) -> Option<&str> {
        response.headers().get(HEADER).map(|v| v.to_str().unwrap())
    }

    /// Reviewer finding: a client reloads its listings when the feed shows a change, so a feed
    /// page carries the primary's position though its request wrote nothing; the reload then
    /// waits for the replica or reads the primary.
    #[tokio::test]
    async fn feed_pages_and_start_cursors_carry_a_token() {
        let feed = feed();
        feed.world.personal_drive("alice").await;
        let start = feed.get("/v1/changes/start-cursor").await;
        assert_eq!(start.status(), StatusCode::OK);
        assert_eq!(token(&start), Some("e1:0/7"));
        let body = start.into_body().collect().await.unwrap().to_bytes();
        let cursor: serde_json::Value = serde_json::from_slice(&body).unwrap();
        feed.change().await;

        let path = format!("/v1/changes?cursor={}", cursor["cursor"].as_str().unwrap());
        let page = feed.get(&path).await;
        assert_eq!(page.status(), StatusCode::OK);
        assert_eq!(token(&page), Some("e1:0/7"));
    }

    /// The stream's headers are long gone when a change arrives: the token comes as a comment
    /// before the change.
    #[tokio::test]
    async fn the_change_stream_sends_a_token_before_each_change() {
        let feed = feed();
        feed.world.personal_drive("alice").await;
        let response = feed.get("/v1/changes/watch").await;
        assert_eq!(response.status(), StatusCode::OK);
        let mut body = response.into_body().into_data_stream();
        let mut text = String::new();
        let mut changed = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while !text.contains("data:") {
            if !changed && text.contains("retry:") {
                feed.change().await;
                changed = true;
            }
            let chunk = tokio::time::timeout_at(deadline, body.next())
                .await
                .expect("a change in time")
                .expect("the stream is open")
                .unwrap();
            text.push_str(std::str::from_utf8(&chunk).unwrap());
        }
        let comment = text
            .find(": consistency e1:0/7\n")
            .expect("a token comment");
        assert!(comment < text.find("data:").unwrap(), "{text}");
    }
}

/// Phase 8 (T10): the token names the tenant's placement epoch, and a token from another
/// placement reads the primary. Handlers route the tenant through a router as the extractor
/// does; the catalog places it at the epoch a test asks for (2 after one move).
mod placement {
    use axum::extract::State;
    use rustdrive_application::fakes::FakeWorld;
    use rustdrive_application::fakes::tenant_directory::FakeTenantDirectory;
    use rustdrive_application::tenancy::ShardServices;
    use rustdrive_domain::OrgId;
    use rustdrive_domain::shard::{
        Placement, PlacementEpoch, PlacementState, Shard, ShardId, short_id_for,
    };

    use super::*;

    #[derive(Clone)]
    struct Routed {
        router: Arc<TenantRouter>,
        world: Arc<FakeWorld>,
    }

    impl Routed {
        async fn route(&self) {
            self.router.services(self.world.tenant()).await.unwrap();
        }
    }

    async fn routed_read(State(r): State<Routed>) -> String {
        r.route().await;
        seen().await
    }

    async fn routed_write(State(r): State<Routed>) -> (StatusCode, String) {
        r.route().await;
        wrote().await
    }

    /// A router whose catalog places the world's tenant on `s1` at `epoch`, behind the layer;
    /// `s1`'s primary is at `16/B374D848`, `s0`'s at `0/5`.
    fn app(epoch: i64) -> Router {
        let s1: Arc<dyn WalPositions> = Arc::new(Positions(Some(0x16_B374_D848)));
        let s0: Arc<dyn WalPositions> = Arc::new(Positions(Some(0x5)));
        let s1 = (ShardId::parse("s1").unwrap(), s1);
        app_with(epoch, ShardPositions::new([(ShardId::single(), s0), s1]))
    }

    /// [`app`] with `positions` as the layer's sources.
    fn app_with(epoch: i64, positions: ShardPositions) -> Router {
        let world = FakeWorld::new();
        let s1 = ShardId::parse("s1").unwrap();
        let directory = Arc::new(FakeTenantDirectory::new(world.ids.clone()));
        directory.add_shard(Shard::open(s1.clone()));
        let tenant = world.tenant();
        directory.put_placement(Placement {
            tenant,
            org: OrgId::new("org-placed"),
            short_id: short_id_for(tenant),
            shard: s1.clone(),
            epoch: PlacementEpoch(epoch),
            state: PlacementState::Active,
        });
        let shard = ShardServices::unbound(s1, world.services.clone());
        let state = Routed {
            router: Arc::new(TenantRouter::new([shard], directory)),
            world: Arc::new(world),
        };
        let router = Router::new()
            .route("/read", get(routed_read))
            .route("/write", get(routed_write).post(routed_write))
            .with_state(state);
        layer(router, Some(positions))
    }

    #[tokio::test]
    async fn a_response_token_names_the_tenants_placement() {
        for method in [Method::POST, Method::GET] {
            let (_, token, _) = send(app(2), method, "/write", None).await;
            assert_eq!(token.as_deref(), Some("e2:16/B374D848"));
        }
    }

    #[tokio::test]
    async fn a_token_of_an_earlier_placement_reads_the_primary() {
        for old in ["e1:16/B374D848", "16/B374D848"] {
            let (_, _, body) = send(app(2), Method::GET, "/read", Some(old)).await;
            assert_eq!(body, format!("{:?}", ReadConsistency::Primary), "{old}");
        }
        let (_, _, body) = send(app(2), Method::GET, "/read", Some("e2:0/A")).await;
        let current = ReadConsistency::AtLeast(WalPosition::new(0xA));
        assert_eq!(body, format!("{current:?}"));
    }

    /// Reviewer finding: a token's position comes from the tenant's shard. A position from
    /// another shard's database under the right epoch would be trusted on this shard's
    /// replica; with no source for the tenant's shard the response carries no token at all.
    #[tokio::test]
    async fn the_token_position_comes_from_the_tenants_shard() {
        let (_, token, _) = send(app(1), Method::POST, "/write", None).await;
        assert_eq!(token.as_deref(), Some("e1:16/B374D848"));

        let s0: Arc<dyn WalPositions> = Arc::new(Positions(Some(0x5)));
        let only_s0 = ShardPositions::new([(ShardId::single(), s0)]);
        let (status, token, _) = send(app_with(1, only_s0), Method::POST, "/write", None).await;
        assert_eq!((status, token), (StatusCode::CREATED, None));
    }

    /// A request routed to no tenant takes the only shard's position, and none when the node has
    /// several shards.
    #[tokio::test]
    async fn an_unrouted_request_gets_a_token_only_from_a_single_shard_node() {
        let write = || Router::new().route("/write", get(wrote).post(wrote));
        let (_, token, _) = send(
            layer(write(), Some(on_s0(Some(0x5)))),
            Method::POST,
            "/write",
            None,
        )
        .await;
        assert_eq!(token.as_deref(), Some("e1:0/5"));

        let source: Arc<dyn WalPositions> = Arc::new(Positions(Some(0x5)));
        let two = ShardPositions::new([
            (ShardId::single(), source.clone()),
            (ShardId::parse("s1").unwrap(), source),
        ]);
        let (_, token, _) = send(layer(write(), Some(two)), Method::POST, "/write", None).await;
        assert_eq!(token, None);
    }

    /// The api role's wiring: one position source serves a router of one shard only.
    #[test]
    fn one_source_is_refused_for_a_router_of_several_shards() {
        let world = FakeWorld::new();
        let source: Arc<dyn WalPositions> = Arc::new(Positions(Some(0x5)));
        let single = TenantRouter::single(world.services.clone());
        assert!(ShardPositions::sole(&single, source.clone()).is_some());

        let directory = Arc::new(FakeTenantDirectory::new(world.ids.clone()));
        let shards = ["s0", "s1"]
            .map(|id| ShardServices::unbound(ShardId::parse(id).unwrap(), world.services.clone()));
        let two = TenantRouter::new(shards, directory);
        assert!(ShardPositions::sole(&two, source).is_none());
    }

    /// A phase-7 client's token keeps working for a tenant that never moved.
    #[tokio::test]
    async fn a_phase_7_token_keeps_its_read_for_a_never_moved_tenant() {
        let (_, _, body) = send(app(1), Method::GET, "/read", Some("0/A")).await;
        let at = ReadConsistency::AtLeast(WalPosition::new(0xA));
        assert_eq!(body, format!("{at:?}"));
    }
}
