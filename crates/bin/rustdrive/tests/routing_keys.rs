//! Phase 8 task 3.3 (decision T7): routing keys on two shards.
//!
//! A catalog database and two shard databases (`s0`, `s1`), each tenant created on its shard
//! and placed in the catalog. Every key is created through a tenant router (node A), so the use
//! cases reserve it in the catalog; it is then used through another router whose placement
//! cache is cold (node B):
//!
//! - a share link and a file request through the HTTP routes, an S3 key and a WebDAV app
//!   password through the credential authenticator, and a site through the sites role;
//! - an unknown and a revoked share-link token answer byte-identical 404s and count against
//!   the same failed-open limit;
//! - a revoked S3 key of `s1` is refused by the verifier that cached it once its follower of
//!   `s1`'s events has seen the revocation;
//! - a route naming another tenant than the row's answers as an unknown token (the shard
//!   re-checks the tenant);
//! - publishing slug `docs` on `s1` while `s0` holds it is `slug_taken`;
//! - a file request whose shard transaction failed while the catalog could not take the
//!   reservation back leaves a route that `catalog.routes_reconcile` deletes once it is past
//!   the grace period (an in-flight create of the same key restarts it), and a route deleted
//!   from the catalog is restored.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped when
//! unset. Each test runs in fresh databases, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::{Body, Bytes};
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::content::ContentKeys;
use rustdrive_application::credentials::{CredentialSettings, CredentialVerifier};
use rustdrive_application::fakes::{
    FakeAuditLog, FakeAuthenticator, FakeBlobStore, FakeHooks, FakeKms, FakeRoleDirectory,
};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::tenant_directory::{
    PlacementChanges, Reservation, TenantDirectory,
};
use rustdrive_application::ports::{CredentialAuthenticator, Presented, Wake};
use rustdrive_application::publishing::Publishing;
use rustdrive_application::tenancy::routes_reconcile::{RoutesReconcile, ShardRoutes};
use rustdrive_application::tenancy::{
    DirectoryCache, RoutingKeys, ShardServices, TenantRouter, TenantServices,
};
use rustdrive_application::usecases::access_keys::{NewAccessKey, create_access_key};
use rustdrive_application::usecases::drives;
use rustdrive_application::usecases::file_requests::{NewFileRequest, create_request};
use rustdrive_application::usecases::links::{CreateLink, create_link, revoke_link};
use rustdrive_application::usecases::sites::publish::{PublishOutcome, PublishSite, publish_site};
use rustdrive_application::usecases::sites::serve::SiteServer;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::tree::{CreateFolder, create_folder};
use rustdrive_application::usecases::upload::{SimpleUpload, simple_upload};
use rustdrive_application::{AppError, ErrorCode, RequestContext, Services, Settings};
use rustdrive_domain::shard::{Placement, PlacementPolicy, RoutingKeyKind, Shard, ShardId};
use rustdrive_domain::{
    CredentialKind, LinkRole, Node, NodeId, NodeName, OrgId, Permission, Rate, Role, Scope,
    SiteTarget, SubjectId, TenantId, UploadLimits, UploadTarget,
};
use rustdrive_http::{ApiState, AppState};
use rustdrive_postgres::catalog::{CatalogDb, PgCatalogRoutes, PgShardRoutes, PgTenantDirectory};
use rustdrive_postgres::{Database, DbSettings, PgAuthz, PgRateLimiter, PgUnitOfWork};
use rustdrive_sites::SitesState;
use rustdrive_sites::host::SiteShards;
use sqlx::Connection;
use tower::ServiceExt;

const ADMIN: &str = "RUSTDRIVE_TEST_DATABASE_URL";
const SITES_DOMAIN: &str = "sites.test";
/// Failed opens of unknown or gone link tokens allowed per client.
const FAILED_OPENS: u32 = 2;

/// A database created for one test, dropped when the test ends (pass or fail).
struct TestDb {
    admin_url: String,
    name: String,
    url: String,
}

impl TestDb {
    async fn create(admin_url: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "rd_test_routes_{}_{}_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        );
        let mut admin = sqlx::PgConnection::connect(admin_url).await.unwrap();
        // `name` is a fixed prefix plus digits and underscores, so interpolating it is safe.
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&mut admin)
            .await
            .unwrap();
        let (base, _) = admin_url.rsplit_once('/').unwrap();
        Self {
            admin_url: admin_url.to_owned(),
            url: format!("{base}/{name}"),
            name,
        }
    }

    fn settings(&self) -> DbSettings {
        DbSettings {
            url: self.url.clone(),
            max_connections: 8,
        }
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let (url, name) = (self.admin_url.clone(), self.name.clone());
        // Drop runs inside the test's runtime, so the cleanup gets a runtime of its own.
        let cleanup = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let mut admin = sqlx::PgConnection::connect(&url).await.unwrap();
                let sql = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
                sqlx::query(sqlx::AssertSqlSafe(sql))
                    .execute(&mut admin)
                    .await
                    .unwrap();
            });
        });
        let _ = cleanup.join();
    }
}

/// A directory whose releases fail, like a catalog that went away between the reservation
/// and the failed shard commit.
#[derive(Debug)]
struct ReleasesFail(Arc<dyn TenantDirectory>);

#[async_trait]
impl TenantDirectory for ReleasesFail {
    async fn placement(&self, tenant: TenantId) -> Result<Option<Placement>, AppError> {
        self.0.placement(tenant).await
    }

    async fn by_org(&self, org: &OrgId) -> Result<Option<Placement>, AppError> {
        self.0.by_org(org).await
    }

    async fn route(&self, kind: RoutingKeyKind, key: &str) -> Result<Option<TenantId>, AppError> {
        self.0.route(kind, key).await
    }

    async fn reserve_route(
        &self,
        kind: RoutingKeyKind,
        key: &str,
        tenant: TenantId,
    ) -> Result<Reservation, AppError> {
        self.0.reserve_route(kind, key, tenant).await
    }

    async fn release_route(
        &self,
        _kind: RoutingKeyKind,
        _key: &str,
        _tenant: TenantId,
    ) -> Result<(), AppError> {
        Err(AppError::unavailable("the catalog is unavailable"))
    }

    async fn provision(
        &self,
        org: &OrgId,
        policy: &PlacementPolicy,
    ) -> Result<Placement, AppError> {
        self.0.provision(org, policy).await
    }

    async fn activate(&self, tenant: TenantId) -> Result<(), AppError> {
        self.0.activate(tenant).await
    }

    async fn shards(&self) -> Result<Vec<Shard>, AppError> {
        self.0.shards().await
    }

    async fn subscribe(&self) -> Result<PlacementChanges, AppError> {
        self.0.subscribe().await
    }
}

struct ShardDb {
    id: ShardId,
    _db: TestDb,
    database: Database,
    services: Services,
}

/// The catalog, `s0` (carol's tenant) and `s1` (alice's), and node A's router.
struct World {
    _catalog_db: TestDb,
    catalog: CatalogDb,
    shards: Vec<ShardDb>,
    /// Node A: creates every key.
    node_a: Arc<TenantRouter>,
    alice: RequestContext,
    carol: RequestContext,
    alice_root: NodeId,
    carol_root: NodeId,
}

fn shard_id(id: &str) -> ShardId {
    ShardId::parse(id).unwrap()
}

/// One shard's services; the rate limiter is `limits`, shared by every shard as the catalog's
/// is in production.
fn shard_services(db: &Database, limits: &Arc<PgRateLimiter>) -> Services {
    let kms = Arc::new(FakeKms);
    let mut settings = Settings::default();
    settings.links.failed_opens = Rate {
        burst: FAILED_OPENS,
        per: Duration::from_hours(1),
    };
    settings.sites.domain = Some(SITES_DOMAIN.to_owned());
    Services {
        uow: Arc::new(PgUnitOfWork::new(db)),
        authz: Arc::new(PgAuthz::new(db)),
        blobs: Arc::new(FakeBlobStore::default()),
        keys: ContentKeys::new(kms.clone()),
        kms,
        audit: Arc::new(FakeAuditLog::default()),
        hooks: Arc::new(FakeHooks::default()),
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        relationships: Relationships::without_graph(Arc::new(PgUnitOfWork::new(db))),
        rate_limiter: limits.clone(),
        search: Arc::new(rustdrive_postgres::PgSearchIndex::new(db)),
        schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
        routes: RoutingKeys::local(),
        settings,
    }
}

impl World {
    async fn new() -> Option<Self> {
        let Ok(admin) = std::env::var(ADMIN) else {
            eprintln!("skipping: {ADMIN} not set");
            return None;
        };
        let catalog_db = TestDb::create(&admin).await;
        let catalog = CatalogDb::connect_lazy(&catalog_db.settings()).unwrap();
        catalog.migrate().await.unwrap();
        let mut shards = Vec::new();
        // The rate limits live in the catalog (T3), shared by every shard.
        let limits = Arc::new(PgRateLimiter::on_catalog(&catalog));
        for id in ["s0", "s1"] {
            let db = TestDb::create(&admin).await;
            let database = Database::connect_lazy(&db.settings()).unwrap();
            database.migrate().await.unwrap();
            let services = shard_services(&database, &limits);
            shards.push(ShardDb {
                id: shard_id(id),
                _db: db,
                database,
                services,
            });
        }
        let directory = PgTenantDirectory::new(&catalog, Arc::new(UuidV7Ids));
        for shard in &shards {
            directory
                .register_shard(&Shard::open(shard.id.clone()))
                .await
                .unwrap();
        }
        let carol = place(&catalog, &shards[0], "carol").await;
        let alice = place(&catalog, &shards[1], "alice").await;
        let node_a = Arc::new(router(
            &shards,
            Arc::new(DirectoryCache::new(Arc::new(directory))),
        ));
        let alice_root = root(&node_a, &alice).await;
        let carol_root = root(&node_a, &carol).await;
        Some(Self {
            _catalog_db: catalog_db,
            catalog,
            shards,
            node_a,
            alice,
            carol,
            alice_root,
            carol_root,
        })
    }

    /// A node with a cold placement cache (node B).
    fn cold_node(&self) -> Arc<TenantRouter> {
        Arc::new(router(&self.shards, self.fresh_cache()))
    }

    fn fresh_cache(&self) -> Arc<dyn TenantDirectory> {
        let directory = PgTenantDirectory::new(&self.catalog, Arc::new(UuidV7Ids));
        Arc::new(DirectoryCache::new(Arc::new(directory)))
    }

    async fn services(&self, ctx: &RequestContext) -> TenantServices {
        self.node_a.services(ctx.tenant).await.unwrap()
    }

    /// The `/v1` routes of `node`.
    fn http(node: &Arc<TenantRouter>) -> axum::Router {
        rustdrive_http::router(
            ApiState {
                probes: Vec::new(),
                draining: Arc::new(AtomicBool::new(false)),
                probe_timeout: Duration::from_secs(1),
            },
            AppState {
                auth: Arc::new(FakeAuthenticator::default()),
                router: node.clone(),
            },
        )
    }

    async fn route_count(&self, tenant: TenantId, kind: RoutingKeyKind) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM routing_keys WHERE tenant_id = $1 AND kind = $2")
            .bind(tenant.as_uuid())
            .bind(kind.as_str())
            .fetch_one(self.catalog.pool())
            .await
            .unwrap()
    }

    fn reconcile(&self) -> RoutesReconcile {
        let shards = self.shards.iter().map(|s| {
            let routes: Arc<dyn ShardRoutes> = Arc::new(PgShardRoutes::new(&s.database));
            (s.id.clone(), routes)
        });
        RoutesReconcile::new(Arc::new(PgCatalogRoutes::new(&self.catalog)), shards)
    }
}

fn router(shards: &[ShardDb], directory: Arc<dyn TenantDirectory>) -> TenantRouter {
    let shards = shards.iter().map(|s| {
        let binding = Arc::new(PgUnitOfWork::new(&s.database));
        ShardServices::new(s.id.clone(), s.services.clone(), binding)
    });
    TenantRouter::new(shards, directory)
}

/// `subject`'s tenant (organization `org-<subject>`) created on `shard` and placed there.
async fn place(catalog: &CatalogDb, shard: &ShardDb, subject: &str) -> RequestContext {
    let roles = BTreeSet::from([Role::Member]);
    let caller = Caller {
        org: OrgId::new(format!("org-{subject}")),
        subject: SubjectId::new(subject),
        roles: roles.clone(),
    };
    let provisioner = Provisioner::new(&shard.services, KmsKeyId("test-master".into()));
    let tenant = provisioner.resolve(&caller).await.unwrap();
    let short_id: String = sqlx::query_scalar("SELECT short_id FROM tenants WHERE id = $1")
        .bind(tenant.as_uuid())
        .fetch_one(shard.database.pool())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO tenant_placements (tenant_id, org_id, short_id, shard_id, state)
         VALUES ($1, $2, $3, $4, 'active')",
    )
    .bind(tenant.as_uuid())
    .bind(caller.org.as_str())
    .bind(short_id)
    .bind(shard.id.as_str())
    .execute(catalog.pool())
    .await
    .unwrap();
    let mut permissions = permissions_for(&roles);
    permissions.insert(Permission::PublishSite);
    RequestContext {
        install_permissions: std::collections::BTreeSet::new(),
        tenant,
        subject: SubjectId::new(subject),
        permissions,
        roles,
        scopes: BTreeSet::from([Scope::Read, Scope::Write]),
        request_id: None,
    }
}

async fn root(node: &TenantRouter, ctx: &RequestContext) -> NodeId {
    let s = node.services(ctx.tenant).await.unwrap();
    drives::list_drives(&s, ctx).await.unwrap()[0].drive.root
}

async fn folder(s: &Services, ctx: &RequestContext, parent: NodeId, name: &str) -> Node {
    let cmd = CreateFolder {
        parent,
        name: name.into(),
    };
    create_folder(s, ctx, cmd).await.unwrap()
}

async fn upload(
    s: &Services,
    ctx: &RequestContext,
    parent: NodeId,
    name: &str,
    data: &'static [u8],
) -> Node {
    let upload = SimpleUpload {
        target: UploadTarget::NewFile {
            parent,
            name: NodeName::parse(name).unwrap(),
        },
        mime_type: "text/html".into(),
        body: Box::pin(futures::stream::iter([Ok(Bytes::from_static(data))])),
    };
    simple_upload(s, ctx, upload).await.unwrap().node
}

fn new_link(node: NodeId) -> CreateLink {
    CreateLink {
        node,
        role: LinkRole::View,
        expires_at: None,
        password: None,
        max_downloads: None,
    }
}

fn new_request(folder: NodeId) -> NewFileRequest {
    NewFileRequest {
        folder,
        title: "Receipts".into(),
        instructions: None,
        limits: UploadLimits::default(),
        require_sign_in: false,
        expires_at: None,
    }
}

/// Status and body of `GET uri` on `app`.
async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Bytes) {
    let request = Request::get(uri).body(Body::empty()).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    (
        status,
        response.into_body().collect().await.unwrap().to_bytes(),
    )
}

/// A token no link or request was ever issued for.
fn unknown_token() -> String {
    rustdrive_application::usecases::links::Token::generate()
        .unwrap()
        .encode()
}

#[tokio::test(flavor = "multi_thread")]
async fn links_and_file_requests_of_s1_open_through_a_cold_node() {
    let Some(w) = World::new().await else { return };
    let s = w.services(&w.alice).await;
    let docs = folder(&s, &w.alice, w.alice_root, "docs").await;
    let link = create_link(&s, &w.alice, new_link(docs.id)).await.unwrap();
    let request = create_request(&s, &w.alice, new_request(docs.id))
        .await
        .unwrap();
    assert_eq!(
        w.route_count(w.alice.tenant, RoutingKeyKind::ShareLink)
            .await,
        1
    );
    assert_eq!(
        w.route_count(w.alice.tenant, RoutingKeyKind::FileRequest)
            .await,
        1
    );

    let node_b = World::http(&w.cold_node());
    let (status, body) = get(&node_b, &format!("/v1/s/{}", link.token)).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let opened: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(opened["node"]["name"], "docs");
    let (status, body) = get(&node_b, &format!("/v1/r/{}", request.token)).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let opened: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(opened["title"], "Receipts");

    // Closed requests stop routing: their token answers as an unknown one.
    let (unknown, unknown_body) = get(&node_b, &format!("/v1/r/{}", unknown_token())).await;
    assert_eq!(unknown, StatusCode::NOT_FOUND);
    rustdrive_application::usecases::file_requests::delete_request(
        &s,
        &w.alice,
        request.request.id,
    )
    .await
    .unwrap();
    assert_eq!(
        w.route_count(w.alice.tenant, RoutingKeyKind::FileRequest)
            .await,
        0
    );
    let deleted = get(&node_b, &format!("/v1/r/{}", request.token)).await;
    assert_eq!(deleted, (unknown, unknown_body));
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_and_revoked_tokens_answer_the_same_404_and_share_one_limit() {
    let Some(w) = World::new().await else { return };
    let s = w.services(&w.alice).await;
    let docs = folder(&s, &w.alice, w.alice_root, "docs").await;
    let revoked = create_link(&s, &w.alice, new_link(docs.id)).await.unwrap();
    let live = create_link(&s, &w.alice, new_link(docs.id)).await.unwrap();
    revoke_link(&s, &w.alice, revoked.link.id).await.unwrap();
    assert_eq!(
        w.route_count(w.alice.tenant, RoutingKeyKind::ShareLink)
            .await,
        1
    );

    let node_b = World::http(&w.cold_node());
    let unknown = get(&node_b, &format!("/v1/s/{}", unknown_token())).await;
    let gone = get(&node_b, &format!("/v1/s/{}", revoked.token)).await;
    assert_eq!(unknown.0, StatusCode::NOT_FOUND);
    assert_eq!(gone, unknown, "byte-identical answers");
    // Both counted as failed opens of this client: even the live link is refused now.
    let (status, _) = get(&node_b, &format!("/v1/s/{}", live.token)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test(flavor = "multi_thread")]
async fn access_keys_of_s1_authenticate_through_a_cold_node() {
    let Some(w) = World::new().await else { return };
    let s = w.services(&w.alice).await;
    let roles = Arc::new(FakeRoleDirectory::default());
    let verifier =
        CredentialVerifier::new(&s, roles, CredentialSettings::default()).routed(w.cold_node());
    // The verifier's follower of s1's events, started before anything is cached.
    let mut follower = verifier.revocation_follower(&shard_id("s1")).unwrap();
    follower.on_wake(Wake::Resync).await.unwrap();
    let presented = |key: &str| Presented {
        key_id: key.to_owned(),
        client_ip: Some(IpAddr::from([198, 51, 100, 7])),
    };
    let key = |kind| NewAccessKey {
        kind,
        label: "laptop".into(),
        read_only: false,
        root: None,
        expires_at: None,
    };
    let s3 = create_access_key(&s, &w.alice, key(CredentialKind::S3))
        .await
        .unwrap();
    let dav = create_access_key(&s, &w.alice, key(CredentialKind::Webdav))
        .await
        .unwrap();
    assert_eq!(
        w.route_count(w.alice.tenant, RoutingKeyKind::AccessKey)
            .await,
        2
    );

    let s3_id = presented(s3.credential.key_id.as_str());
    let secret = verifier.s3_secret(&s3_id).await.unwrap();
    assert_eq!(secret.expose(), s3.secret.expose());
    let principal = verifier.s3_principal(&s3_id).await.unwrap();
    assert_eq!(principal.ctx.tenant, w.alice.tenant);
    let dav_id = presented(dav.credential.key_id.as_str());
    let principal = verifier.basic(&dav_id, &dav.secret).await.unwrap();
    assert_eq!(principal.ctx.tenant, w.alice.tenant);

    // A revoked key is no longer routed, and the verifier that cached it drops it once its
    // follower of s1 has seen the revocation: refused like an unknown key.
    for revoked in [&dav, &s3] {
        rustdrive_application::usecases::access_keys::revoke_access_key(
            &s,
            &w.alice,
            revoked.credential.key_id.as_str(),
        )
        .await
        .unwrap();
    }
    assert_eq!(
        w.route_count(w.alice.tenant, RoutingKeyKind::AccessKey)
            .await,
        0
    );
    let seq = {
        let mut tx = w.shards[1].services.uow.begin().await.unwrap();
        tx.event_reader().safe_watermark().await.unwrap()
    };
    follower.on_wake(Wake::Committed(seq)).await.unwrap();
    let refused = verifier.basic(&dav_id, &dav.secret).await.unwrap_err();
    assert!(refused.is(ErrorCode::Unauthenticated), "{refused:?}");
    let refused = verifier.s3_secret(&s3_id).await.unwrap_err();
    assert!(refused.is(ErrorCode::Unauthenticated), "{refused:?}");
    let unknown = verifier
        .s3_secret(&presented("RDKAAAAAAAAAAAAAAAAA"))
        .await
        .unwrap_err();
    assert!(unknown.is(ErrorCode::Unauthenticated), "{unknown:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_route_naming_another_tenant_answers_as_an_unknown_token() {
    let Some(w) = World::new().await else { return };
    // Dave's tenant shares s1 with alice's: the routed shard holds the row, of another tenant.
    let dave = place(&w.catalog, &w.shards[1], "dave").await;
    let s = w.services(&w.alice).await;
    let docs = folder(&s, &w.alice, w.alice_root, "docs").await;
    let link = create_link(&s, &w.alice, new_link(docs.id)).await.unwrap();
    let request = create_request(&s, &w.alice, new_request(docs.id))
        .await
        .unwrap();
    // A bad repair points both routes at dave.
    sqlx::query("UPDATE routing_keys SET tenant_id = $1 WHERE tenant_id = $2")
        .bind(dave.tenant.as_uuid())
        .bind(w.alice.tenant.as_uuid())
        .execute(w.catalog.pool())
        .await
        .unwrap();

    let node_b = World::http(&w.cold_node());
    let unknown = get(&node_b, &format!("/v1/s/{}", unknown_token())).await;
    assert_eq!(unknown.0, StatusCode::NOT_FOUND);
    let misrouted = get(&node_b, &format!("/v1/s/{}", link.token)).await;
    assert_eq!(misrouted, unknown, "byte-identical answers");
    let unknown = get(&node_b, &format!("/v1/r/{}", unknown_token())).await;
    assert_eq!(unknown.0, StatusCode::NOT_FOUND);
    let misrouted = get(&node_b, &format!("/v1/r/{}", request.token)).await;
    assert_eq!(misrouted, unknown, "byte-identical answers");
}

/// Previews and confirms publishing `folder` at `slug` (the Rustdrive target).
async fn publish(
    s: &Services,
    ctx: &RequestContext,
    folder: NodeId,
    slug: &str,
) -> Result<PublishOutcome, AppError> {
    let preview = preview(s, ctx, folder, slug).await?;
    confirm(s, ctx, folder, slug, preview).await
}

fn publish_cmd(folder: NodeId, slug: &str, token: Option<String>) -> PublishSite {
    PublishSite {
        folder,
        target: SiteTarget::Rustdrive,
        slug: slug.to_owned(),
        custom_domain: None,
        spa_fallback: false,
        listings: false,
        csp: None,
        arns_name: None,
        confirmation_token: token,
    }
}

fn publishing() -> Publishing {
    Publishing {
        ipfs: None,
        remote_pinning: None,
        arweave: None,
        confirmations: rustdrive_application::confirmations::Confirmations::default(),
        arweave_settings: rustdrive_application::publishing::ArweaveSettings::default(),
    }
}

async fn preview(
    s: &Services,
    ctx: &RequestContext,
    folder: NodeId,
    slug: &str,
) -> Result<String, AppError> {
    match publish_site(s, &publishing(), ctx, publish_cmd(folder, slug, None)).await? {
        PublishOutcome::Preview(preview) => Ok(preview.token.token),
        PublishOutcome::Published(_) => panic!("a preview publishes nothing"),
    }
}

async fn confirm(
    s: &Services,
    ctx: &RequestContext,
    folder: NodeId,
    slug: &str,
    token: String,
) -> Result<PublishOutcome, AppError> {
    publish_site(
        s,
        &publishing(),
        ctx,
        publish_cmd(folder, slug, Some(token)),
    )
    .await
}

/// The sites role of `node`: one server per shard.
fn sites(w: &World, node: Arc<TenantRouter>) -> axum::Router {
    let servers = w.shards.iter().map(|shard| {
        let server = SiteServer::from_services(&shard.services, Duration::from_secs(60));
        (shard.id.clone(), server)
    });
    let shards = SiteShards::routed(node, servers);
    let state = SitesState::new(shards, SITES_DOMAIN, "default-src 'self'").unwrap();
    rustdrive_sites::router(state, axum::Router::new())
}

async fn site_get(app: &axum::Router, slug: &str) -> (StatusCode, Bytes) {
    let request = Request::get("/")
        .header("host", format!("{slug}.{SITES_DOMAIN}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    (
        status,
        response.into_body().collect().await.unwrap().to_bytes(),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn site_slugs_are_unique_across_shards_and_served_through_a_cold_node() {
    let Some(w) = World::new().await else { return };
    let alice_s = w.services(&w.alice).await;
    let carol_s = w.services(&w.carol).await;
    let alice_site = folder(&alice_s, &w.alice, w.alice_root, "site").await;
    upload(
        &alice_s,
        &w.alice,
        alice_site.id,
        "index.html",
        b"alice on s1",
    )
    .await;
    let carol_site = folder(&carol_s, &w.carol, w.carol_root, "site").await;
    upload(
        &carol_s,
        &w.carol,
        carol_site.id,
        "index.html",
        b"carol on s0",
    )
    .await;

    // alice previews `docs` while it is free; carol (on s0) then publishes it first.
    let early = preview(&alice_s, &w.alice, alice_site.id, "docs")
        .await
        .unwrap();
    publish(&carol_s, &w.carol, carol_site.id, "docs")
        .await
        .unwrap();
    let refused = confirm(&alice_s, &w.alice, alice_site.id, "docs", early).await;
    assert!(refused.unwrap_err().is(ErrorCode::SlugTaken));
    let refused = preview(&alice_s, &w.alice, alice_site.id, "docs").await;
    assert!(refused.unwrap_err().is(ErrorCode::SlugTaken));
    publish(&alice_s, &w.alice, alice_site.id, "handbook")
        .await
        .unwrap();
    assert_eq!(
        w.route_count(w.alice.tenant, RoutingKeyKind::SiteSlug)
            .await,
        1
    );

    let node_b = sites(&w, w.cold_node());
    assert_eq!(
        site_get(&node_b, "handbook").await,
        (StatusCode::OK, Bytes::from_static(b"alice on s1"))
    );
    assert_eq!(
        site_get(&node_b, "docs").await,
        (StatusCode::OK, Bytes::from_static(b"carol on s0"))
    );
    let (status, _) = site_get(&node_b, "nowhere").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A republish under a new slug frees the old one.
    publish(&alice_s, &w.alice, alice_site.id, "manual")
        .await
        .unwrap();
    let kind = RoutingKeyKind::SiteSlug;
    let node = w.fresh_cache();
    assert_eq!(node.route(kind, "handbook").await.unwrap(), None);
    assert_eq!(
        node.route(kind, "manual").await.unwrap(),
        Some(w.alice.tenant)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn routes_reconcile_drops_an_orphaned_reservation_and_restores_a_lost_route() {
    let Some(w) = World::new().await else { return };
    // Node A's catalog fails releases: a failed shard commit leaves its reservation behind.
    let directory = Arc::new(PgTenantDirectory::new(&w.catalog, Arc::new(UuidV7Ids)));
    let faulty = router(&w.shards, Arc::new(ReleasesFail(directory)));
    let s = faulty.services(w.alice.tenant).await.unwrap();
    let docs = folder(&s, &w.alice, w.alice_root, "docs").await;
    let file = upload(&s, &w.alice, docs.id, "a.txt", b"a").await;
    let link = create_link(&s, &w.alice, new_link(docs.id)).await.unwrap();
    // A request on a file passes authorization, then fails inside the shard transaction.
    let failed = create_request(&s, &w.alice, new_request(file.id)).await;
    assert!(failed.unwrap_err().is(ErrorCode::InvalidRequest));
    assert_eq!(
        w.route_count(w.alice.tenant, RoutingKeyKind::FileRequest)
            .await,
        1
    );
    // The link's route is lost.
    sqlx::query("DELETE FROM routing_keys WHERE kind = 'share_link'")
        .execute(w.catalog.pool())
        .await
        .unwrap();
    let node_b = World::http(&w.cold_node());
    let (status, _) = get(&node_b, &format!("/v1/s/{}", link.token)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Within the grace period the reservation stays (a create may still be in flight).
    let report = w.reconcile().run().await.unwrap();
    assert_eq!(
        (report.removed, report.restored, report.conflicts),
        (0, 1, 0)
    );
    assert_eq!(report.shards_failed, Vec::<ShardId>::new());
    assert_eq!(
        w.route_count(w.alice.tenant, RoutingKeyKind::FileRequest)
            .await,
        1
    );
    let (status, _) = get(&node_b, &format!("/v1/s/{}", link.token)).await;
    assert_eq!(status, StatusCode::OK);

    // Past it, a create of the same key in flight restarts the grace period: the route stays.
    let age = "UPDATE routing_keys SET created_at = now() - interval '2 hours'";
    sqlx::query(age).execute(w.catalog.pool()).await.unwrap();
    let orphan: String =
        sqlx::query_scalar("SELECT key FROM routing_keys WHERE kind = 'file_request'")
            .fetch_one(w.catalog.pool())
            .await
            .unwrap();
    let catalog = PgTenantDirectory::new(&w.catalog, Arc::new(UuidV7Ids));
    let again = catalog
        .reserve_route(RoutingKeyKind::FileRequest, &orphan, w.alice.tenant)
        .await
        .unwrap();
    assert_eq!(again, Reservation::AlreadyHeld);
    let report = w.reconcile().run().await.unwrap();
    assert_eq!(
        (report.removed, report.restored, report.conflicts),
        (0, 0, 0)
    );

    // Past it with nothing in flight, the orphan goes; the link's route stays.
    sqlx::query(age).execute(w.catalog.pool()).await.unwrap();
    let report = w.reconcile().run().await.unwrap();
    assert_eq!(
        (report.removed, report.restored, report.conflicts),
        (1, 0, 0)
    );
    assert_eq!(
        w.route_count(w.alice.tenant, RoutingKeyKind::FileRequest)
            .await,
        0
    );
    assert_eq!(
        w.route_count(w.alice.tenant, RoutingKeyKind::ShareLink)
            .await,
        1
    );
}
