//! Read transactions with a replica pool (phase 7, decision S7).
//!
//! With `RUSTDRIVE_TEST_DATABASE_URL` (a superuser), the "replica" is the test database itself,
//! reached as a role that may only `SELECT`, and not from `permissions`. A use case that wrote,
//! or read grants, through the replica pool would fail. The server is not in recovery, so it is
//! never taken as caught up with a token: such reads fall back to the primary after the wait.
//!
//! With `RUSTDRIVE_TEST_REPLICA_PRIMARY_URL` and `RUSTDRIVE_TEST_REPLICA_URL` as well (the pair
//! of `deploy/compose.replica.yaml`, whose replica applies WAL two seconds late), a token waits
//! for the real replica or falls back to the primary, and a read without one sees the lag.
//!
//! Each test skips when its variables are unset, and drops the databases and roles it creates.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use metrics_exporter_prometheus::{PrometheusBuilder, PrometheusRecorder};
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::authz::RebacAuthz;
use rustdrive_application::consistency;
use rustdrive_application::fakes::{FakeAuditLog, FakeBlobStore, FakeHooks, FakeKms, FakeRebac};
use rustdrive_application::outbox::{DeliveryTiming, Relationships};
use rustdrive_application::ports::WalPositions;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::tenancy;
use rustdrive_application::tenancy::consistency::Placement as TokenPlacement;
use rustdrive_application::usecases::drives;
use rustdrive_application::usecases::metadata::{self, Change, WriteMetadata};
use rustdrive_application::usecases::sharing::grants::{self, NewGrant};
use rustdrive_application::usecases::sharing::shared_with_me::shared_with_me;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::tree::{self, CreateFolder, ListChildren};
use rustdrive_application::{
    ReadConsistency, ReadTarget, RequestContext, Services, Settings, UnitOfWork, WalPosition,
};
use rustdrive_domain::shard::{PlacementEpoch, ShardId};
use rustdrive_domain::{
    Cipher, MetadataWriter, NodeId, OrgId, Role, Scope, ShareRole, Subject, SubjectId, Tenant,
    TenantId,
};
use rustdrive_postgres::{
    Database, DbSettings, PgAuthz, PgRateLimiter, PgUnitOfWork, PgWalPositions, ReplicaPool,
};
use sqlx::Connection;
use uuid::Uuid;

const ORG: &str = "acme";

/// Runs `sql` as the administrator of `admin_url`.
async fn admin(admin_url: &str, sql: String) {
    let mut conn = sqlx::PgConnection::connect(admin_url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .execute(&mut conn)
        .await
        .unwrap();
}

/// `url` with its database name replaced, and its user and password when `login` is given.
fn database_url(url: &str, name: &str, login: Option<&str>) -> String {
    let (scheme, rest) = url.split_once("://").unwrap();
    let (base, _) = rest.rsplit_once('/').unwrap();
    match login {
        Some(login) => {
            let host = base.rsplit_once('@').map_or(base, |(_, host)| host);
            format!("{scheme}://{login}@{host}/{name}")
        }
        None => format!("{scheme}://{base}/{name}"),
    }
}

/// A unique name: `prefix` plus digits and underscores, safe to interpolate into SQL.
fn unique(prefix: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!(
        "{prefix}_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed),
    )
}

/// A fresh, migrated database, and a login role that may only read it, `permissions` excepted.
/// Both are dropped with this value, pass or fail.
struct Scratch {
    admin_url: String,
    name: String,
    role: String,
    db: Database,
}

impl Scratch {
    async fn new(admin_url: &str) -> Self {
        let name = unique("rd_replica");
        let role = format!("{name}_reader");
        admin(admin_url, format!("CREATE DATABASE {name}")).await;
        let db = Database::connect_lazy(&DbSettings {
            url: database_url(admin_url, &name, None),
            max_connections: 8,
        })
        .unwrap();
        db.migrate().await.unwrap();
        admin(
            admin_url,
            format!("CREATE ROLE {role} LOGIN PASSWORD 'reader'"),
        )
        .await;
        let grants = [
            format!("GRANT CONNECT ON DATABASE {name} TO {role}"),
            format!("GRANT USAGE ON SCHEMA public TO {role}"),
            format!("GRANT SELECT ON ALL TABLES IN SCHEMA public TO {role}"),
            format!("REVOKE SELECT ON permissions FROM {role}"),
        ];
        for sql in grants {
            admin(&database_url(admin_url, &name, None), sql).await;
        }
        Self {
            admin_url: admin_url.to_owned(),
            name,
            role,
            db,
        }
    }

    /// The database as the read-only role, as a replica pool waiting at most `max_wait`.
    fn replica(&self, max_wait: Duration) -> ReplicaPool {
        self.replica_of_size(max_wait, 4)
    }

    /// [`Self::replica`] with `max_connections` connections.
    fn replica_of_size(&self, max_wait: Duration, max_connections: u32) -> ReplicaPool {
        let login = format!("{}:reader", self.role);
        let settings = DbSettings {
            url: database_url(&self.admin_url, &self.name, Some(&login)),
            max_connections,
        };
        ReplicaPool::connect_lazy(&settings, max_wait).unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let (url, name, role) = (self.admin_url.clone(), self.name.clone(), self.role.clone());
        // Drop runs inside the test's runtime, so the cleanup gets a runtime of its own.
        let cleanup = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                admin(&url, format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")).await;
                admin(&url, format!("DROP ROLE IF EXISTS {role}")).await;
            });
        });
        let _ = cleanup.join();
    }
}

async fn scratch() -> Option<Scratch> {
    let Ok(admin_url) = std::env::var("RUSTDRIVE_TEST_DATABASE_URL") else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL unset");
        return None;
    };
    Some(Scratch::new(&admin_url).await)
}

/// A tenant whose organization and short ID derive from `id`, so several fit in one database.
fn tenant(id: TenantId) -> Tenant {
    let n = id.as_uuid().as_u128() & 0xFFFF;
    Tenant {
        id,
        org: OrgId::new(format!("org-replica-{n}")),
        name: "Org".into(),
        short_id: format!("replica{n:05}"),
        cipher: Cipher::default(),
        kms_key_id: "k".into(),
        convergence_secret_wrapped: vec![0],
        locator_secret_wrapped: vec![0],
        object_secret_wrapped: vec![0],
        quota_bytes: None,
        created_at: time::OffsetDateTime::now_utc(),
    }
}

/// A recorder for this thread (tests run on a current-thread runtime), and its counter values.
fn recorder() -> PrometheusRecorder {
    PrometheusBuilder::new().build_recorder()
}

fn reads(recorder: &PrometheusRecorder, target: ReadTarget) -> u64 {
    let line = format!(
        "rustdrive_replica_reads_total{{target=\"{}\",shard=\"s0\"}} ",
        target.as_str()
    );
    recorder
        .handle()
        .render()
        .lines()
        .find_map(|l| l.strip_prefix(&line).map(|v| v.parse().unwrap()))
        .unwrap_or(0)
}

#[tokio::test]
async fn reads_without_a_token_run_on_the_replica_which_refuses_writes() {
    let Some(scratch) = scratch().await else {
        return;
    };
    let recorder = recorder();
    let _local = metrics::set_default_local_recorder(&recorder);
    let db = scratch
        .db
        .clone()
        .with_replica(scratch.replica(Duration::ZERO));
    let uow = PgUnitOfWork::new(&db);
    let id = TenantId::from_uuid(Uuid::from_u128(0x7101));
    let mut tx = uow.begin().await.unwrap();
    tx.tenants().insert_if_absent(&tenant(id)).await.unwrap();
    tx.commit().await.unwrap();

    let mut read = uow.begin_read(ReadConsistency::Eventual).await.unwrap();
    assert_eq!(read.target(), ReadTarget::Replica);
    let found = read.repos().tenants().get(id).await.unwrap();
    assert_eq!(found.map(|t| t.name), Some("Org".to_owned()));
    let other = tenant(TenantId::from_uuid(Uuid::from_u128(0x7102)));
    assert!(
        read.repos()
            .tenants()
            .insert_if_absent(&other)
            .await
            .is_err()
    );
    drop(read);

    // A read that must use the primary was never the replica's to serve: it is not counted.
    let read = uow.begin_read(ReadConsistency::Primary).await.unwrap();
    assert_eq!(read.target(), ReadTarget::Primary);
    read.finish().await.unwrap();
    assert_eq!(reads(&recorder, ReadTarget::Replica), 1);
    assert_eq!(reads(&recorder, ReadTarget::Primary), 0);
}

/// The test server is not in recovery, so no token is ever replayed there.
#[tokio::test]
async fn a_token_the_replica_has_not_replayed_reads_the_primary_after_the_wait() {
    let Some(scratch) = scratch().await else {
        return;
    };
    let token = PgWalPositions::new(&scratch.db).current().await.unwrap();
    for wait in [Duration::ZERO, Duration::from_millis(150)] {
        let db = scratch.db.clone().with_replica(scratch.replica(wait));
        let uow = PgUnitOfWork::new(&db);
        let started = Instant::now();
        let read = uow
            .begin_read(ReadConsistency::AtLeast(token))
            .await
            .unwrap();
        let waited = started.elapsed();
        assert_eq!(read.target(), ReadTarget::Primary, "{wait:?}");
        assert!(waited >= wait, "{waited:?} < {wait:?}");
        assert!(waited < wait + Duration::from_secs(1), "{waited:?}");
        read.finish().await.unwrap();
    }
}

/// One listing opens several read transactions; only the first waits for a lagging replica.
#[tokio::test]
async fn a_request_waits_for_the_replica_once() {
    let Some(scratch) = scratch().await else {
        return;
    };
    // Long enough that three waits (1.2 s) can never pass for one plus a loaded runner's overhead.
    let wait = Duration::from_millis(400);
    let uow = PgUnitOfWork::new(&scratch.db.clone().with_replica(scratch.replica(wait)));
    // Open the pools' connections first, so the timing below counts waits, not connects.
    for consistency in [ReadConsistency::Eventual, ReadConsistency::Primary] {
        uow.begin_read(consistency)
            .await
            .unwrap()
            .finish()
            .await
            .unwrap();
    }
    let token = ReadConsistency::AtLeast(WalPosition::new(1));
    let started = Instant::now();
    let (targets, _) = consistency::scope(token, async {
        let mut targets = Vec::new();
        for _ in 0..3 {
            let read = uow.begin_read(consistency::current()).await.unwrap();
            targets.push(read.target());
            read.finish().await.unwrap();
        }
        targets
    })
    .await;
    assert_eq!(targets, [ReadTarget::Primary; 3]);
    let waited = started.elapsed();
    assert!(waited >= wait && waited < wait * 2, "{waited:?}");
}

/// Phase 8 (T10), reviewer finding: a token from another placement of the tenant is a position
/// on another database. The request's reads go to the primary without trying the replica, and
/// the first is counted as a read the replica could not serve (`target="primary"`), once.
#[tokio::test]
async fn a_token_of_another_placement_reads_the_primary_counted_once() {
    let Some(scratch) = scratch().await else {
        return;
    };
    let recorder = recorder();
    let _local = metrics::set_default_local_recorder(&recorder);
    // A replica that would serve any token at once, were it asked.
    let uow = PgUnitOfWork::new(
        &scratch
            .db
            .clone()
            .with_replica(scratch.replica(Duration::ZERO)),
    );
    let read = ReadConsistency::AtLeast(WalPosition::new(1));
    let sent = Some(PlacementEpoch::FIRST);
    let request = async {
        tenancy::consistency::note_placement(&ShardId::single(), PlacementEpoch(2));
        let mut targets = Vec::new();
        for _ in 0..3 {
            let read = uow.begin_read(consistency::current()).await.unwrap();
            targets.push(read.target());
            read.finish().await.unwrap();
        }
        targets
    };
    let placed = tenancy::consistency::scope(sent, TokenPlacement::default(), request);
    let (targets, _) = consistency::scope(read, placed).await;
    assert_eq!(targets, [ReadTarget::Primary; 3]);
    assert_eq!(reads(&recorder, ReadTarget::Primary), 1);
    assert_eq!(reads(&recorder, ReadTarget::Replica), 0);
}

/// Any client may send a token far ahead. Its wait borrows the replica connection for one check
/// at a time, so other reads still get the replica; and a pool whose connections are all in use
/// sends a read to the primary without giving up on the replica.
#[tokio::test]
async fn a_far_token_pins_no_connection_and_a_busy_pool_keeps_the_replica() {
    let Some(scratch) = scratch().await else {
        return;
    };
    let replica = scratch.replica_of_size(Duration::from_millis(1500), 1);
    let uow = PgUnitOfWork::new(&scratch.db.clone().with_replica(replica));
    let far = ReadConsistency::AtLeast(WalPosition::new(u64::MAX));
    let waiting = {
        let uow = uow.clone();
        tokio::spawn(async move { uow.begin_read(far).await.unwrap().target() })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;

    let held = uow.begin_read(ReadConsistency::Eventual).await.unwrap();
    assert_eq!(
        held.target(),
        ReadTarget::Replica,
        "the wait pinned the pool"
    );
    // The only connection is in use: this read times out to the primary.
    let busy = uow.begin_read(ReadConsistency::Eventual).await.unwrap();
    assert_eq!(busy.target(), ReadTarget::Primary);
    busy.finish().await.unwrap();
    held.finish().await.unwrap();
    // A busy pool did not mark the replica down.
    let read = uow.begin_read(ReadConsistency::Eventual).await.unwrap();
    assert_eq!(read.target(), ReadTarget::Replica);
    read.finish().await.unwrap();
    assert_eq!(waiting.await.unwrap(), ReadTarget::Primary);
}

#[tokio::test]
async fn an_unreachable_replica_sends_reads_to_the_primary() {
    let Some(scratch) = scratch().await else {
        return;
    };
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let settings = DbSettings {
        url: format!("postgres://nobody:none@127.0.0.1:{port}/none"),
        max_connections: 1,
    };
    let replica = ReplicaPool::connect_lazy(&settings, Duration::from_millis(50)).unwrap();
    let uow = PgUnitOfWork::new(&scratch.db.clone().with_replica(replica));
    let consistencies = [
        ReadConsistency::Eventual,
        ReadConsistency::AtLeast(WalPosition::new(1)),
        ReadConsistency::Eventual,
    ];
    for (i, consistency) in consistencies.into_iter().enumerate() {
        let started = Instant::now();
        let read = uow.begin_read(consistency).await.unwrap();
        assert_eq!(read.target(), ReadTarget::Primary);
        read.finish().await.unwrap();
        // After the first failure, reads skip the replica for `RETRY_AFTER` without trying it.
        if i > 0 {
            assert!(started.elapsed() < Duration::from_millis(100), "{i}");
        }
    }
}

#[tokio::test]
async fn the_primary_position_grows_with_each_commit() {
    let Some(scratch) = scratch().await else {
        return;
    };
    let positions = PgWalPositions::new(&scratch.db);
    let before = positions.current().await.unwrap();
    let uow = PgUnitOfWork::new(&scratch.db);
    let mut tx = uow.begin().await.unwrap();
    let id = TenantId::from_uuid(Uuid::from_u128(0x7103));
    tx.tenants().insert_if_absent(&tenant(id)).await.unwrap();
    tx.commit().await.unwrap();
    assert!(positions.current().await.unwrap() > before);
}

/// The use cases over Postgres, as `serve` wires them with the `ReBAC` backend (an in-memory
/// graph): `RebacAuthz` reads the primary.
fn services(db: &Database) -> (Services, Arc<FakeRebac>) {
    let kms = Arc::new(FakeKms);
    let uow = Arc::new(PgUnitOfWork::new(db));
    let rebac = Arc::new(FakeRebac::default());
    let authz = RebacAuthz::new(rebac.clone(), uow.clone(), Arc::new(PgAuthz::new(db)));
    let services = Services {
        uow: uow.clone(),
        authz: Arc::new(authz),
        blobs: Arc::new(FakeBlobStore::default()),
        keys: rustdrive_application::content::ContentKeys::new(kms.clone()),
        kms,
        audit: Arc::new(FakeAuditLog::default()),
        hooks: Arc::new(FakeHooks::default()),
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        relationships: Relationships::new(rebac.clone(), uow, DeliveryTiming::default()),
        rate_limiter: Arc::new(PgRateLimiter::new(db)),
        search: Arc::new(rustdrive_postgres::PgSearchIndex::new(db)),
        schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        settings: Settings::default(),
    };
    (services, rebac)
}

async fn sign_in(s: &Services, rebac: &FakeRebac, subject: &str) -> RequestContext {
    let roles = BTreeSet::from([Role::Member]);
    let caller = Caller {
        org: OrgId::new(ORG),
        subject: SubjectId::new(subject),
        roles: roles.clone(),
    };
    let provisioner = Provisioner::new(s, KmsKeyId("test-master".into()));
    let tenant = provisioner.resolve(&caller).await.unwrap();
    rebac.add_org_member(&OrgId::new(ORG), &SubjectId::new(subject));
    RequestContext {
        install_permissions: std::collections::BTreeSet::new(),
        tenant,
        subject: SubjectId::new(subject),
        permissions: permissions_for(&roles),
        roles,
        scopes: BTreeSet::from([Scope::Read, Scope::Write]),
        request_id: None,
    }
}

fn children(parent: NodeId) -> ListChildren {
    ListChildren {
        parent,
        query: rustdrive_application::ports::tree_repo::ChildQuery::default(),
        page: PageRequest::first(50),
    }
}

/// Seeds Alice's drive (a shared folder with a metadata document) through the primary, then
/// runs every switched read without a token, so on the replica, which cannot write and cannot
/// read `permissions`: each succeeds, and every read transaction ran on the replica.
#[tokio::test]
async fn listings_and_metadata_reads_use_the_replica_but_never_for_writes_or_grants() {
    let Some(scratch) = scratch().await else {
        return;
    };
    let db = scratch
        .db
        .clone()
        .with_replica(scratch.replica(Duration::ZERO));
    let (s, rebac) = services(&db);
    let alice = sign_in(&s, &rebac, "alice").await;
    let bob = sign_in(&s, &rebac, "bob").await;
    let drive = drives::list_drives(&s, &alice).await.unwrap()[0]
        .drive
        .clone();
    let cmd = CreateFolder {
        parent: drive.root,
        name: "shared".into(),
    };
    let folder = tree::create_folder(&s, &alice, cmd).await.unwrap();
    let grant = NewGrant {
        node: folder.id,
        subject: Subject::User(bob.subject.clone()),
        role: ShareRole::Viewer,
    };
    grants::grant(&s, &alice, grant).await.unwrap();
    let write = WriteMetadata {
        node: folder.id,
        namespace: "app.example".into(),
        writer: MetadataWriter::User,
        change: Change::Replace(serde_json::json!({"k": "v"})),
    };
    metadata::write_metadata(&s, &alice, write, |_| Ok(()))
        .await
        .unwrap();

    let recorder = recorder();
    let _local = metrics::set_default_local_recorder(&recorder);
    let ((), outcome) = consistency::scope(ReadConsistency::Eventual, async {
        let node = tree::get_node(&s, &alice, folder.id).await.unwrap();
        assert_eq!(node.node.name.as_str(), "shared");
        let page = tree::list_children(&s, &alice, children(drive.root))
            .await
            .unwrap();
        assert_eq!(page.items.len(), 1);
        // Bob cannot read Alice's root: the filtered listing reads his grants' index rows.
        let page = tree::list_children(&s, &bob, children(drive.root))
            .await
            .unwrap();
        assert_eq!(page.items[0].node.id, folder.id);
        let trash = tree::list_trash(&s, &alice, drive.id, &PageRequest::first(10))
            .await
            .unwrap();
        assert_eq!(trash.items.len(), 0);
        let shared = shared_with_me(&s, &bob, &PageRequest::first(10))
            .await
            .unwrap();
        assert_eq!(shared.items[0].node.id, folder.id);
        metadata::get_metadata(&s, &alice, folder.id, "app.example")
            .await
            .unwrap();
        let docs = metadata::list_metadata(&s, &alice, folder.id)
            .await
            .unwrap();
        assert_eq!(docs.len(), 1);
    })
    .await;
    assert!(!outcome.committed);
    assert!(reads(&recorder, ReadTarget::Replica) >= 9);
    // The guard holds: through the replica pool, grants cannot be read at all.
    let replica = db.replica().unwrap().pool();
    let denied = sqlx::query("SELECT 1 FROM permissions")
        .execute(replica)
        .await;
    assert!(denied.is_err());
    assert_eq!(reads(&recorder, ReadTarget::Primary), 0);
}

/// The pair of `deploy/compose.replica.yaml`: its replica applies WAL two seconds late.
struct Pair {
    primary: Scratch,
    replica_url: String,
}

async fn pair() -> Option<Pair> {
    let (Ok(primary), Ok(replica)) = (
        std::env::var("RUSTDRIVE_TEST_REPLICA_PRIMARY_URL"),
        std::env::var("RUSTDRIVE_TEST_REPLICA_URL"),
    ) else {
        eprintln!("skipping: RUSTDRIVE_TEST_REPLICA_PRIMARY_URL or _REPLICA_URL unset");
        return None;
    };
    let scratch = Scratch::new(&primary).await;
    let replica_url = database_url(&replica, &scratch.name, None);
    // Wait until the replica has replayed the database and its migrations: replaying their
    // DDL would end replica sessions opened earlier (a conflict with recovery).
    let migrated = PgWalPositions::new(&scratch.db).current().await.unwrap();
    let started = Instant::now();
    while !replayed(&replica_url, migrated).await {
        assert!(started.elapsed() < Duration::from_secs(30), "no replica");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Some(Pair {
        primary: scratch,
        replica_url,
    })
}

/// Whether the replica at `url` (its database may not exist yet) has replayed `position`.
async fn replayed(url: &str, position: WalPosition) -> bool {
    let Ok(mut conn) = sqlx::PgConnection::connect(url).await else {
        return false;
    };
    sqlx::query_scalar("SELECT pg_last_wal_replay_lsn() >= $1::text::pg_lsn")
        .bind(position.to_string())
        .fetch_one(&mut conn)
        .await
        .unwrap_or(false)
}

impl Pair {
    fn uow(&self, max_wait: Duration) -> PgUnitOfWork {
        let settings = DbSettings {
            url: self.replica_url.clone(),
            max_connections: 4,
        };
        let replica = ReplicaPool::connect_lazy(&settings, max_wait).unwrap();
        PgUnitOfWork::new(&self.primary.db.clone().with_replica(replica))
    }

    /// Inserts a tenant through the primary and returns it with the position after the commit.
    async fn write(&self, n: u128) -> (TenantId, WalPosition) {
        let id = TenantId::from_uuid(Uuid::from_u128(0x7200 + n));
        let uow = PgUnitOfWork::new(&self.primary.db);
        let mut tx = uow.begin().await.unwrap();
        tx.tenants().insert_if_absent(&tenant(id)).await.unwrap();
        tx.commit().await.unwrap();
        let token = PgWalPositions::new(&self.primary.db).current().await;
        (id, token.unwrap())
    }
}

async fn sees(
    uow: &PgUnitOfWork,
    consistency: ReadConsistency,
    id: TenantId,
) -> (ReadTarget, bool) {
    let mut read = uow.begin_read(consistency).await.unwrap();
    let found = read.repos().tenants().get(id).await.unwrap().is_some();
    (read.target(), found)
}

#[tokio::test]
async fn a_delayed_replica_serves_a_token_once_caught_up_and_the_primary_until_then() {
    let Some(pair) = pair().await else {
        return;
    };
    let (first, token) = pair.write(1).await;
    let id = first;
    // Without a token: the replica, two seconds behind.
    let lagging = pair.uow(Duration::from_millis(200));
    assert_eq!(
        sees(&lagging, ReadConsistency::Eventual, id).await,
        (ReadTarget::Replica, false)
    );
    // With it and a 200 ms wait: the primary.
    let started = Instant::now();
    assert_eq!(
        sees(&lagging, ReadConsistency::AtLeast(token), id).await,
        (ReadTarget::Primary, true)
    );
    assert!(started.elapsed() >= Duration::from_millis(200));
    // With a wait longer than the lag: the replica, once it has replayed the write.
    let patient = pair.uow(Duration::from_secs(5));
    let (id, token) = pair.write(2).await;
    let started = Instant::now();
    assert_eq!(
        sees(&patient, ReadConsistency::AtLeast(token), id).await,
        (ReadTarget::Replica, true)
    );
    assert!(started.elapsed() >= Duration::from_secs(1), "no lag seen");
    // Caught up, the replica serves both writes at once.
    let started = Instant::now();
    assert_eq!(
        sees(&lagging, ReadConsistency::AtLeast(token), first).await,
        (ReadTarget::Replica, true)
    );
    assert!(started.elapsed() < Duration::from_millis(200));
}
