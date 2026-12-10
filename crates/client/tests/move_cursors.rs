//! A tenant move does not break its clients' positions (phase 8, decision T16;
//! `docs/api/changes.md`, "Tenant moves"): the API is served in process over two PostgreSQL
//! shards and the catalog (in `s0`'s database), and tenant A moves from `s0` to `s1` between
//! two batches of changes.
//!
//! - A change cursor handed out before the move lists, after it, exactly the later changes; a
//!   cursor from before the first batch lists all of them, each once, in order.
//! - An SSE stream resumed with `Last-Event-ID` from before the move continues with the later
//!   changes only.
//! - A webhook subscription receives each event once per `webhook-id`: the deliveries made on
//!   `s0` move with the tenant, and the `s1` dispatcher, whose position predates the copied
//!   events, adds no second delivery for them. The receiver is the scripted egress client, so
//!   the requests stay behind the egress guard.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser: the stand-in copier turns triggers off);
//! skipped when unset.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

#[path = "support/json_mover.rs"]
mod json_mover;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use json_mover::JsonMover;
use rustdrive_api_types::changes::{ListChangesQuery, WatchChangesQuery};
use rustdrive_api_types::files::{CreateFileRequest, CreateKind};
use rustdrive_api_types::webhooks::{CreateWebhookRequest, WebhookFilter};
use rustdrive_application::audit::{AuditWriter, CheckpointPolicy, WriterSettings};
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::content::ContentKeys;
use rustdrive_application::fakes::{
    FakeAuthenticator, FakeBlobStore, FakeEgress, FakeEventBus, FakeHooks, FakeKms,
    FakeRoleDirectory, FakeSingletonLock,
};
use rustdrive_application::jobs::{Backoff, JobRegistry, JobRunner, WorkerSettings};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::tenant_moves::MoveStep;
use rustdrive_application::tenancy::moves::{
    MoveDeps, MoveSettings, TenantMoves, UnwiredReplicator,
};
use rustdrive_application::tenancy::{ShardServices, TenantRouter};
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::webhooks::WebhookSettings;
use rustdrive_application::usecases::webhooks::deliver::{DeliverJob, DeliveryPorts};
use rustdrive_application::usecases::webhooks::dispatch::Dispatcher;
use rustdrive_application::{RequestContext, Services, Settings};
use rustdrive_client::Client;
use rustdrive_client::types::PageQuery;
use rustdrive_domain::shard::{Shard, ShardId};
use rustdrive_domain::{OrgId, Role, Scope, SubjectId, TenantId};
use rustdrive_http::watch::{WatchHub, WatchSettings};
use rustdrive_http::{ApiState, AppState, router};
use rustdrive_postgres::catalog::{CatalogDb, PgMoveStore, PgShardMoveControl, PgTenantDirectory};
use rustdrive_postgres::{Database, DbSettings, PgAuditLog, PgAuthz, PgRateLimiter, PgUnitOfWork};
use sqlx::Connection;
use uuid::Uuid;

const TOKEN: &str = "admin-a";

fn s0() -> ShardId {
    ShardId::single()
}

fn s1() -> ShardId {
    ShardId::parse("s1").unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cursor_a_stream_and_a_webhook_span_a_move() {
    let Some(world) = World::new().await else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is unset");
        return;
    };
    let client = Client::new(&world.base).unwrap().with_token(TOKEN);
    let root = client
        .list_drives(&PageQuery::default())
        .await
        .unwrap()
        .drives[0]
        .root_id;
    let webhook = CreateWebhookRequest {
        target_url: "https://hooks.example.test/rd".into(),
        filter: WebhookFilter {
            kinds: vec!["file.created".into()],
            ..WebhookFilter::default()
        },
    };
    client.create_webhook(&webhook).await.unwrap();
    let start = client.start_cursor().await.unwrap().cursor;

    // Before the move, on s0: three folders, read by the feed, the stream and the webhook.
    let mut folders = Vec::new();
    for n in 0..3 {
        folders.push(create_folder(&client, root, &format!("before {n}")).await);
    }
    let before = list_all(&client, &start).await;
    assert_eq!(created(&before.0), folders);
    let mut stream = client
        .watch_changes(
            &WatchChangesQuery {
                cursor: Some(start.clone()),
                ..WatchChangesQuery::default()
            },
            None,
        )
        .await
        .unwrap();
    let streamed = read_changes(&mut stream, 3).await;
    drop(stream);
    assert_eq!(streamed.iter().map(|m| m.1).collect::<Vec<_>>(), folders);
    let last_event_id = streamed.last().unwrap().0.clone();
    world.deliver(&s0()).await;

    world.move_a().await;

    // After the move, on s1: three more folders.
    for n in 0..3 {
        folders.push(create_folder(&client, root, &format!("after {n}")).await);
    }
    let after = list_all(&client, &before.1).await;
    assert_eq!(
        created(&after.0),
        folders[3..],
        "the old cursor goes on from there"
    );
    let everything = list_all(&client, &start).await;
    assert_eq!(
        created(&everything.0),
        folders,
        "each change once, in order"
    );

    let mut resumed = client
        .watch_changes(&WatchChangesQuery::default(), Some(&last_event_id))
        .await
        .unwrap();
    let streamed = read_changes(&mut resumed, 3).await;
    assert_eq!(
        streamed.iter().map(|m| m.1).collect::<Vec<_>>(),
        folders[3..]
    );

    // Deliveries: s1 dispatches (its position is before every copied event) and delivers;
    // s0 has nothing left of A to deliver.
    world.deliver(&s1()).await;
    world.deliver(&s0()).await;
    let delivered = world.delivered();
    let ids: BTreeSet<&String> = delivered.iter().map(|(id, _)| id).collect();
    assert_eq!(ids.len(), delivered.len(), "a webhook-id delivered twice");
    let bodies: Vec<Uuid> = delivered
        .iter()
        .map(|(_, body)| {
            *folders
                .iter()
                .find(|f| body.contains(&f.to_string()))
                .unwrap_or_else(|| panic!("a delivery of another file: {body}"))
        })
        .collect();
    assert_eq!(bodies, folders, "each event delivered once, in order");
}

async fn create_folder(client: &Client, parent: Uuid, name: &str) -> Uuid {
    let request = CreateFileRequest {
        name: name.into(),
        parent_id: parent,
        kind: CreateKind::Folder,
        shortcut_target_id: None,
        description: None,
    };
    client.create_file(&request, None).await.unwrap().id
}

/// Every change after `cursor` up to now, and the cursor to go on from.
async fn list_all(
    client: &Client,
    cursor: &str,
) -> (Vec<rustdrive_api_types::changes::Change>, String) {
    let mut cursor = cursor.to_owned();
    let mut changes = Vec::new();
    loop {
        let query = ListChangesQuery {
            cursor: cursor.clone(),
            drive_id: None,
            page_size: None,
        };
        let page = client.list_changes(&query).await.unwrap();
        changes.extend(page.changes);
        cursor = page.next_cursor;
        if page.up_to_date {
            return (changes, cursor);
        }
    }
}

/// The files of the `file.created` changes, in order.
fn created(changes: &[rustdrive_api_types::changes::Change]) -> Vec<Uuid> {
    changes
        .iter()
        .filter(|c| c.kind == "file.created")
        .filter_map(|c| c.file_id)
        .collect()
}

/// The first `count` `file.created` messages of an SSE stream: `(id, file)`.
async fn read_changes(
    stream: &mut rustdrive_client::ByteStream,
    count: usize,
) -> Vec<(String, Uuid)> {
    let mut text = String::new();
    let mut messages = Vec::new();
    while messages.len() < count {
        let chunk = tokio::time::timeout(Duration::from_secs(20), stream.chunk())
            .await
            .expect("the stream went quiet")
            .unwrap()
            .expect("the stream ended");
        text.push_str(std::str::from_utf8(&chunk).unwrap());
        while let Some(end) = text.find("\n\n") {
            let block: String = text.drain(..end + 2).collect();
            messages.extend(created_message(&block));
        }
    }
    messages
}

fn created_message(block: &str) -> Option<(String, Uuid)> {
    let field = |name: &str| {
        block
            .lines()
            .find_map(|l| l.strip_prefix(name).map(str::trim_start))
    };
    let change: rustdrive_api_types::changes::Change =
        serde_json::from_str(field("data:")?).unwrap();
    (change.kind == "file.created")
        .then(|| (field("id:").unwrap().to_owned(), change.file_id.unwrap()))
}

// ---- the stack ----

struct World {
    base: String,
    s0: Database,
    s1: Database,
    catalog: CatalogDb,
    tenant: TenantId,
    egress: Arc<FakeEgress>,
    roles: Arc<FakeRoleDirectory>,
    _guards: [DropDatabase; 2],
}

impl World {
    async fn new() -> Option<Self> {
        let (s0_db, s0_guard) = fresh_db().await?;
        let (s1_db, s1_guard) = fresh_db().await?;
        s0_db.migrate().await.unwrap();
        s1_db.migrate().await.unwrap();
        let catalog = CatalogDb::connect_lazy(&DbSettings {
            url: s0_guard.url(),
            max_connections: 4,
        })
        .unwrap();
        catalog.migrate().await.unwrap();
        let directory = Arc::new(PgTenantDirectory::new(&catalog, Arc::new(UuidV7Ids)));
        for id in [s0(), s1()] {
            directory.register_shard(&Shard::open(id)).await.unwrap();
        }

        let ctx = provision(&s0_db, "org-a").await;
        let tenant = ctx.tenant;
        let auth = FakeAuthenticator::default();
        auth.insert(TOKEN, ctx);
        let router = TenantRouter::new(
            [
                ShardServices::unbound(s0(), services(&s0_db)),
                ShardServices::unbound(s1(), services(&s1_db)),
            ],
            directory,
        );
        let roles = Arc::new(FakeRoleDirectory::default());
        roles.set(tenant, "root", &[Role::Admin]);
        let world = Self {
            base: serve(router, auth).await,
            s0: s0_db,
            s1: s1_db,
            catalog,
            tenant,
            egress: Arc::new(FakeEgress::default()),
            roles,
            _guards: [s0_guard, s1_guard],
        };
        // Both dispatchers start before any subscription, as they would in production.
        world.deliver(&s0()).await;
        world.deliver(&s1()).await;
        Some(world)
    }

    fn db(&self, shard: &ShardId) -> &Database {
        if *shard == s0() { &self.s0 } else { &self.s1 }
    }

    /// One worker pass on `shard`: dispatch, then run every due `webhook.deliver` job.
    async fn deliver(&self, shard: &ShardId) {
        let db = self.db(shard);
        let uow = Arc::new(PgUnitOfWork::new(db));
        let dispatcher = Dispatcher::new(
            uow.clone(),
            Arc::new(SystemClock),
            Arc::new(UuidV7Ids),
            Duration::from_secs(1),
        );
        while !dispatcher.dispatch_batch().await.unwrap() {}
        let kms = Arc::new(FakeKms);
        let ports = DeliveryPorts {
            uow: uow.clone(),
            authz: Arc::new(PgAuthz::new(db)),
            keys: ContentKeys::new(kms),
            clock: Arc::new(SystemClock),
            ids: Arc::new(UuidV7Ids),
            egress: self.egress.clone(),
            roles: self.roles.clone(),
            settings: WebhookSettings::default(),
        };
        let mut registry = JobRegistry::new();
        registry
            .register(Arc::new(DeliverJob::new(ports)), 1)
            .unwrap();
        let runner = JobRunner::new(
            uow,
            Arc::new(SystemClock),
            Arc::new(registry),
            WorkerSettings {
                worker_id: format!("worker-{shard}"),
                lease: Duration::from_secs(30),
                backoff: Backoff::default(),
            },
        );
        while let Some(job) = runner.claim().await.unwrap() {
            runner.run_claimed(&job).await.unwrap();
        }
    }

    /// Every request the receiver got: `(webhook-id, body)`.
    fn delivered(&self) -> Vec<(String, String)> {
        self.egress
            .requests()
            .into_iter()
            .map(|r| {
                let id = r
                    .headers
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case("webhook-id"))
                    .map(|(_, v)| v.clone())
                    .expect("a webhook-id header");
                (id, String::from_utf8(r.body.to_vec()).unwrap())
            })
            .collect()
    }

    /// Moves A to `s1` the way `rustdrive admin tenant move` does, after the worker's audit
    /// writer and outbox relay have caught up (the drain waits for both).
    async fn move_a(&self) {
        chain(&self.s0).await;
        sqlx::query(
            "UPDATE relationship_outbox SET state = 'delivered', delivered_at = now()
             WHERE state = 'pending'",
        )
        .execute(self.s0.pool())
        .await
        .unwrap();
        let pools = BTreeMap::from([
            (s0(), self.s0.pool().clone()),
            (s1(), self.s1.pool().clone()),
        ]);
        let ids = Arc::new(UuidV7Ids);
        let deps = MoveDeps {
            directory: Arc::new(PgTenantDirectory::new(&self.catalog, ids.clone())),
            store: Arc::new(PgMoveStore::new(&self.catalog)),
            control: Arc::new(PgShardMoveControl::new([
                (s0(), self.s0.clone()),
                (s1(), self.s1.clone()),
            ])),
            mover: Arc::new(JsonMover::new(pools, self.s0.pool()).await),
            replicator: Arc::new(UnwiredReplicator),
            verifier: Arc::new(rustdrive_postgres::moves::PgMoveVerifier::new(
                std::collections::BTreeMap::from([
                    (s0(), self.s0.pool().clone()),
                    (s1(), self.s1.pool().clone()),
                ]),
            )),
            clock: Arc::new(SystemClock),
            ids,
        };
        let settings = MoveSettings {
            poll: Duration::from_millis(50),
            ..MoveSettings::default()
        };
        let moves = TenantMoves::new(deps, settings);
        let started = moves
            .start(&OrgId::new("org-a"), &s1(), false, "test")
            .await
            .unwrap();
        let rested = moves
            .mover("node-a")
            .drive(Some(started.id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rested.step, MoveStep::CleanupPending, "{:?}", rested.error);
        assert_eq!(started.tenant, self.tenant);
    }
}

/// Serves the api router over `router`, as an api node does.
async fn serve(router: TenantRouter, auth: FakeAuthenticator) -> String {
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(router),
    };
    let hub = WatchHub::new(Arc::new(FakeEventBus::default()), WatchSettings::default());
    let app = rustdrive_http::watch::layer(router_fn(health, state), hub);
    let app = rustdrive_http::egress::layer(app, Arc::new(FakeEgress::default()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn router_fn(health: ApiState, state: AppState) -> axum::Router {
    router(health, state)
}

/// Every port over `db`, with the fake blob store and KMS.
fn services(db: &Database) -> Services {
    let kms = Arc::new(FakeKms);
    Services {
        uow: Arc::new(PgUnitOfWork::new(db)),
        authz: Arc::new(PgAuthz::new(db)),
        blobs: Arc::new(FakeBlobStore::default()),
        keys: ContentKeys::new(kms.clone()),
        kms,
        audit: Arc::new(PgAuditLog::new(db)),
        hooks: Arc::new(FakeHooks::default()),
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        relationships: Relationships::without_graph(Arc::new(PgUnitOfWork::new(db))),
        rate_limiter: Arc::new(PgRateLimiter::new(db)),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        search: Arc::new(rustdrive_postgres::PgSearchIndex::new(db)),
        schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
        settings: Settings::default(),
    }
}

/// Provisions `org` on `db` (tenant, KEK, personal drive), records its placement on `s0`, and
/// returns its admin's context.
async fn provision(db: &Database, org: &str) -> RequestContext {
    let services = services(db);
    let provisioner = Provisioner::new(&services, KmsKeyId("test-master".into()));
    let roles = BTreeSet::from([Role::Admin]);
    let caller = Caller {
        org: OrgId::new(org),
        subject: SubjectId::new("root"),
        roles: roles.clone(),
    };
    let tenant = provisioner.resolve(&caller).await.unwrap();
    sqlx::query(
        "INSERT INTO rustdrive_catalog.tenant_placements
             (tenant_id, org_id, short_id, shard_id, state)
         SELECT id, org_id, short_id, 's0', 'active' FROM tenants WHERE id = $1",
    )
    .bind(tenant.as_uuid())
    .execute(db.pool())
    .await
    .unwrap();
    RequestContext {
        tenant,
        subject: SubjectId::new("root"),
        permissions: permissions_for(&roles),
        roles,
        scopes: Scope::ALL.into_iter().collect(),
        request_id: None,
    }
}

/// Chains every pending audited event of `db`.
async fn chain(db: &Database) {
    let writer = AuditWriter::new(
        Arc::new(PgAuditLog::new(db)),
        Arc::new(FakeSingletonLock::default()),
        Arc::new(FakeKms),
        Arc::new(SystemClock),
        WriterSettings {
            batch: 100,
            checkpoints: CheckpointPolicy {
                every_entries: 10_000,
                every: Duration::from_hours(1),
            },
            signing_key: KmsKeyId("audit-key".into()),
        },
    );
    while writer.tick().await.unwrap().appended > 0 {}
}

/// Drops a test database when dropped, connections and all.
struct DropDatabase {
    admin_url: String,
    name: String,
}

impl DropDatabase {
    fn url(&self) -> String {
        let (base, _) = self.admin_url.rsplit_once('/').unwrap();
        format!("{base}/{}", self.name)
    }
}

impl Drop for DropDatabase {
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
                // `name` is `rd_moves_` plus digits and underscores.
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

/// A fresh, empty database, dropped with the returned guard.
async fn fresh_db() -> Option<(Database, DropDatabase)> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_moves_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    let guard = DropDatabase { admin_url, name };
    let db = Database::connect_lazy(&DbSettings {
        url: guard.url(),
        max_connections: 16,
    })
    .unwrap();
    Some((db, guard))
}
