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
//!
//! The same test runs over an online move (phase 9, task 3.6, decisions L7, L8): `s0` on the
//! publisher and `s1` on the subscriber of `scripts/pg_logical_pair.sh` (its `env`:
//! `RUSTDRIVE_LOGICAL_PUBLISHER_URL`, `RUSTDRIVE_LOGICAL_SUBSCRIBER_URL`,
//! `RUSTDRIVE_LOGICAL_PUBLISHER_CONNINFO`; skipped when unset), every PostgreSQL move adapter,
//! and the tenant writing through the API all along the move while both shards' workers chain,
//! dispatch and deliver (the destination's on what the replication brings it). The changes written before, during (refused only under the short
//! fence) and after the move are each listed, streamed and delivered once, in order.
//!
//! Requests go through each shard's tenant gate (`PgUnitOfWork::for_tenant`), as an api node's
//! do: a fence refuses the tenant's writes and a departed source sends the router to the
//! destination.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

#[path = "support/json_mover.rs"]
mod json_mover;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use json_mover::JsonMover;
use rustdrive_api_types::ErrorCode;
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
use rustdrive_application::ports::tenant_moves::{MoveStep, TenantMove, VerifyMode};
use rustdrive_application::tenancy::moves::{
    MoveDeps, MoveRequest, MoveSettings, OnlineSettings, TenantMoves, UnwiredReplicator,
};
use rustdrive_application::tenancy::{ShardServices, TenantPorts, TenantRouter};
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::webhooks::WebhookSettings;
use rustdrive_application::usecases::webhooks::deliver::{DeliverJob, DeliveryPorts};
use rustdrive_application::usecases::webhooks::dispatch::Dispatcher;
use rustdrive_application::{RequestContext, Services, Settings};
use rustdrive_client::Client;
use rustdrive_client::types::PageQuery;
use rustdrive_domain::shard::{MoveModeRequest, Shard, ShardId};
use rustdrive_domain::{OrgId, Role, Scope, SubjectId, TenantId};
use rustdrive_http::watch::{WatchHub, WatchSettings};
use rustdrive_http::{ApiState, AppState, router};
use rustdrive_postgres::catalog::{CatalogDb, PgMoveStore, PgShardMoveControl, PgTenantDirectory};
use rustdrive_postgres::moves::{
    MoverShard, PgMoveVerifier, PgTenantMover, PgTenantReplicator, ReplicationShard,
    ReplicatorSettings,
};
use rustdrive_postgres::{
    Database, DbSettings, PgAuditLog, PgAuthz, PgRateLimiter, PgSearchIndex, PgUnitOfWork,
};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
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
    let Some(admin) = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is unset");
        return;
    };
    let world = World::on(&admin, &admin).await;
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
    world.assert_delivered_once(&folders);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cursor_a_stream_and_a_webhook_span_an_online_move_of_a_writing_tenant() {
    let Some(pair) = Pair::from_env() else {
        eprintln!("skipping: the RUSTDRIVE_LOGICAL_* variables are unset");
        return;
    };
    let world = World::on(&pair.publisher, &pair.subscriber).await;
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

    // The tenant writes all along the move; both shards' workers keep chaining, dispatching
    // and delivering until the move is over: the destination's while the replication brings
    // it the tenant's events, outbox rows and queued deliveries.
    let (stop, source, destination) = (AtomicBool::new(false), s0(), s1());
    let ((), during, (), ()) = tokio::join!(
        async {
            world.move_a_online(&pair).await;
            stop.store(true, Ordering::Release);
        },
        write_folders(&client, root, &stop),
        world.work(&source, &stop),
        world.work(&destination, &stop),
    );
    assert!(!during.is_empty(), "the tenant wrote during the move");
    folders.extend(during);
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
    let streamed = read_changes(&mut resumed, folders.len() - 3).await;
    assert_eq!(
        streamed.iter().map(|m| m.1).collect::<Vec<_>>(),
        folders[3..]
    );

    // The deliveries queued on s0 moved with the tenant; s1 skips the replicated events.
    world.deliver(&s1()).await;
    world.deliver(&s0()).await;
    world.assert_delivered_once(&folders);
}

/// Creates folders through the API every 20 ms until `stop`; the ones created, in order.
/// Writes refused under the fence (`tenant_moving`) are not retried.
async fn write_folders(client: &Client, parent: Uuid, stop: &AtomicBool) -> Vec<Uuid> {
    let mut created = Vec::new();
    let mut n = 0;
    while !stop.load(Ordering::Acquire) {
        n += 1;
        let request = CreateFileRequest {
            name: format!("during {n}"),
            parent_id: parent,
            kind: CreateKind::Folder,
            shortcut_target_id: None,
            description: None,
        };
        match client.create_file(&request, None).await {
            Ok(file) => created.push(file.id),
            Err(err) => assert_eq!(err.code(), Some(ErrorCode::TenantMoving), "{err}"),
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    created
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
    guards: [DropDatabase; 2],
}

impl World {
    /// `s0` (with the catalog) on the server `s0_admin` reaches, `s1` on `s1_admin`'s.
    async fn on(s0_admin: &str, s1_admin: &str) -> Self {
        let (s0_db, s0_guard) = fresh_db(s0_admin).await;
        let (s1_db, s1_guard) = fresh_db(s1_admin).await;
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
        let router = TenantRouter::new([gated(s0(), &s0_db), gated(s1(), &s1_db)], directory);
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
            guards: [s0_guard, s1_guard],
        };
        // Both dispatchers start before any subscription, as they would in production.
        world.deliver(&s0()).await;
        world.deliver(&s1()).await;
        world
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

impl World {
    /// Every request the receiver got carries another `webhook-id`, and their bodies name
    /// `folders`, in order.
    fn assert_delivered_once(&self, folders: &[Uuid]) {
        let delivered = self.delivered();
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

    /// `shard`'s worker until `stop`: the audit writer, then a dispatch and delivery pass,
    /// every 100 ms.
    async fn work(&self, shard: &ShardId, stop: &AtomicBool) {
        while !stop.load(Ordering::Acquire) {
            chain(self.db(shard)).await;
            self.deliver(shard).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Moves A to `s1` online, as `rustdrive admin tenant move --mode online` does, with every
    /// PostgreSQL move adapter (phase 9): the subscriber server replicates from the publisher
    /// as the replication role.
    async fn move_a_online(&self, pair: &Pair) {
        let s0_url = self.guards[0].url();
        pair.grant(&s0_url).await;
        let api = [
            pool_as(&s0_url, "rustdrive_api").await,
            pool_as(&self.guards[1].url(), "rustdrive_api").await,
        ];
        let audit = [
            pool_as(&s0_url, "rustdrive_audit_writer").await,
            pool_as(&self.guards[1].url(), "rustdrive_audit_writer").await,
        ];
        let mover_shard = |n: usize| MoverShard {
            api: api[n].clone(),
            audit: audit[n].clone(),
        };
        let replication = pair.replication_url(&self.guards[0].name);
        let replicator = PgTenantReplicator::new(
            BTreeMap::from([
                (
                    s0(),
                    ReplicationShard::connect_lazy(&s0_url, Some(replication)).unwrap(),
                ),
                (
                    s1(),
                    ReplicationShard::connect_lazy(&self.guards[1].url(), None).unwrap(),
                ),
            ]),
            ReplicatorSettings {
                allow_insecure_transport: true,
                failover: false,
            },
        );
        let ids = Arc::new(UuidV7Ids);
        let deps = MoveDeps {
            directory: Arc::new(PgTenantDirectory::new(&self.catalog, ids.clone())),
            store: Arc::new(PgMoveStore::new(&self.catalog)),
            control: Arc::new(
                PgShardMoveControl::new([(s0(), self.s0.clone()), (s1(), self.s1.clone())])
                    .without_outbox_relay(),
            ),
            mover: Arc::new(PgTenantMover::new(
                BTreeMap::from([(s0(), mover_shard(0)), (s1(), mover_shard(1))]),
                Duration::from_hours(1),
            )),
            replicator: Arc::new(replicator),
            verifier: Arc::new(PgMoveVerifier::new(BTreeMap::from([
                (s0(), api[0].clone()),
                (s1(), api[1].clone()),
            ]))),
            clock: Arc::new(SystemClock),
            ids,
        };
        let settings = MoveSettings {
            poll: Duration::from_millis(50),
            online: OnlineSettings {
                sample_interval: Duration::from_millis(100),
                recheck: Duration::from_millis(300),
                ..OnlineSettings::default()
            },
            ..MoveSettings::default()
        };
        let moves = TenantMoves::new(deps, settings);
        let request = MoveRequest {
            mode: MoveModeRequest::Online,
            verify: Some(VerifyMode::Incremental),
            force: false,
        };
        let org = OrgId::new("org-a");
        let started = moves
            .start_with(&org, &s1(), &request, "test")
            .await
            .unwrap();
        let rested = rest(&moves, &started).await;
        assert_eq!(rested.step, MoveStep::CleanupPending, "{:?}", rested.error);
        let pass3 = &rested.verification.as_ref().unwrap()["post_verify"]["result"];
        assert_eq!(pass3, "matched");
    }
}

/// Drives `m` until it cuts over and rests (or aborts), following it while it waits.
async fn rest(moves: &TenantMoves, m: &TenantMove) -> TenantMove {
    let node = moves.mover("node-a");
    let deadline = Instant::now() + Duration::from_secs(240);
    loop {
        let current = match node.drive(Some(m.id)).await.unwrap() {
            Some(rested) => rested,
            None => moves.get(m.id).await.unwrap().unwrap(),
        };
        if current.step.is_finished() || current.step >= MoveStep::CleanupPending {
            return current;
        }
        assert!(Instant::now() < deadline, "stuck at {current:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The logical pair of `scripts/pg_logical_pair.sh`.
struct Pair {
    publisher: String,
    subscriber: String,
    /// The publisher as the subscriber server reaches it, `key=value` without `dbname`.
    conninfo: String,
}

/// The replication role of L12, created on the publisher server.
const ROLE: &str = "rustdrive_replication";

impl Pair {
    fn from_env() -> Option<Self> {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        Some(Self {
            publisher: var("RUSTDRIVE_LOGICAL_PUBLISHER_URL")?,
            subscriber: var("RUSTDRIVE_LOGICAL_SUBSCRIBER_URL")?,
            conninfo: var("RUSTDRIVE_LOGICAL_PUBLISHER_CONNINFO")?,
        })
    }

    /// `database` on the publisher, as the subscriber server reaches it with the replication
    /// role.
    fn replication_url(&self, database: &str) -> String {
        let field = |key: &str| {
            self.conninfo
                .split_whitespace()
                .find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
                .map(str::to_owned)
        };
        let host = field("host").unwrap_or_default();
        let port = field("port").unwrap_or_else(|| "5432".to_owned());
        format!("postgres://{ROLE}:{ROLE}@{host}:{port}/{database}?sslmode=disable")
    }

    /// The replication role on the publisher, with its grants in the database at `url`.
    async fn grant(&self, url: &str) {
        let role = format!(
            "DO $$ BEGIN
                 IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{ROLE}') THEN
                     CREATE ROLE {ROLE} LOGIN REPLICATION PASSWORD '{ROLE}';
                 END IF;
             END $$;
             ALTER ROLE {ROLE} LOGIN REPLICATION NOSUPERUSER PASSWORD '{ROLE}'"
        );
        let mut admin = PgConnection::connect(&self.publisher).await.unwrap();
        sqlx::raw_sql(AssertSqlSafe(role))
            .execute(&mut admin)
            .await
            .unwrap();
        let mut db = PgConnection::connect(url).await.unwrap();
        sqlx::query("SELECT rustdrive_grant_replication()")
            .execute(&mut db)
            .await
            .unwrap();
    }
}

/// A pool on `url` whose sessions run as `role`, as the mover's credentials do.
async fn pool_as(url: &str, role: &'static str) -> PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .after_connect(move |conn, _| {
            Box::pin(async move {
                sqlx::Executor::execute(conn, AssertSqlSafe(format!("SET ROLE {role}"))).await?;
                Ok(())
            })
        })
        .connect(url)
        .await
        .unwrap()
}

/// Rebuilds the ports that read tenant rows over the tenant's gated unit of work, as the
/// binary's wiring does (`GatedPorts`).
#[derive(Debug)]
struct TenantReads;

impl TenantPorts for TenantReads {
    fn rebind(&self, services: &mut Services) {
        services.authz = Arc::new(PgAuthz::over(services.uow.clone()));
        services.search = Arc::new(PgSearchIndex::over(services.uow.clone()));
        services.relationships = Relationships::without_graph(services.uow.clone());
    }
}

/// Shard `id` over `db`, its transactions bound to each tenant through the gate.
fn gated(id: ShardId, db: &Database) -> ShardServices {
    ShardServices::new(id, services(db), Arc::new(PgUnitOfWork::new(db)))
        .with_ports(Arc::new(TenantReads))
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
        install_permissions: std::collections::BTreeSet::new(),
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
                drop_replication(&url, &name).await;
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

/// What replication objects a failed online move left for database `name` on the server
/// `admin_url` reaches: its subscriptions (detached first) and the slots of its publications,
/// which would keep `DROP DATABASE` from running.
async fn drop_replication(admin_url: &str, name: &str) {
    let (base, _) = admin_url.rsplit_once('/').unwrap();
    if let Ok(mut db) = PgConnection::connect(&format!("{base}/{name}")).await {
        let subs: Vec<String> = sqlx::query_scalar(
            "SELECT subname::text FROM pg_subscription
             WHERE subdbid = (SELECT oid FROM pg_database WHERE datname = current_database())",
        )
        .fetch_all(&mut db)
        .await
        .unwrap_or_default();
        for sub in subs {
            for sql in [
                format!("ALTER SUBSCRIPTION {sub} DISABLE"),
                format!("ALTER SUBSCRIPTION {sub} SET (slot_name = NONE)"),
                format!("DROP SUBSCRIPTION {sub}"),
            ] {
                let _ = sqlx::raw_sql(AssertSqlSafe(sql)).execute(&mut db).await;
            }
        }
    }
    let Ok(mut admin) = PgConnection::connect(admin_url).await else {
        return;
    };
    for _ in 0..20 {
        let left: i64 = sqlx::query_scalar(
            "SELECT count(CASE WHEN active THEN pg_terminate_backend(active_pid)
                               ELSE pg_drop_replication_slot(slot_name) IS NULL END)
             FROM pg_replication_slots WHERE database = $1",
        )
        .bind(name)
        .fetch_one(&mut admin)
        .await
        .unwrap_or(1);
        if left == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

/// A fresh, empty database on the server `admin_url` reaches, dropped with the returned guard.
async fn fresh_db(admin_url: &str) -> (Database, DropDatabase) {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = admin_url.to_owned();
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
    (db, guard)
}
