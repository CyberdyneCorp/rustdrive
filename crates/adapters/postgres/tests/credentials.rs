//! Access keys against PostgreSQL (tasks 1.3 and 1.5): the `access_keys` repository passes the
//! shared `CredentialStore` contract, secrets never reach the table in clear, and a key revoked
//! through one node is refused by another node's credential cache once the event bus wakes it.
//! The KMS and blob store are the in-memory fakes, roles come from the fake role directory.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database, dropped again afterwards.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::content::ContentKeys;
use rustdrive_application::credentials::{CredentialSettings, CredentialVerifier};
use rustdrive_application::fakes::{
    FakeAuditLog, FakeBlobStore, FakeHooks, FakeKms, FakeRoleDirectory,
};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::credential_store::contract;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::{CredentialAuthenticator, EventBus, Presented, Wake};
use rustdrive_application::usecases::access_keys::{
    CreatedAccessKey, NewAccessKey, create_access_key, revoke_access_key,
};
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::{ErrorCode, RequestContext, Services, Settings};
use rustdrive_domain::shard::ShardId;
use rustdrive_domain::{CredentialKind, OrgId, Role, Scope, SubjectId, Timestamp};
use rustdrive_postgres::{Database, DbSettings, PgAuthz, PgEventBus, PgRateLimiter, PgUnitOfWork};
use sqlx::Connection;

/// A fresh database, dropped again when the test ends (pass or fail).
struct TestDb {
    db: Database,
    admin_url: String,
    name: String,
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

async fn fresh_db() -> Option<TestDb> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_test_creds_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    // `name` is letters, digits and underscores only, so interpolating it is safe.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    let (base, _) = admin_url.rsplit_once('/').unwrap();
    let db = Database::connect_lazy(&DbSettings {
        url: format!("{base}/{name}"),
        max_connections: 6,
    })
    .unwrap();
    db.migrate().await.unwrap();
    // The authenticator's rate limits live in the catalog (phase 8, T3), here in this database.
    rustdrive_postgres::catalog::CatalogDb::within(&db)
        .migrate()
        .await
        .unwrap();
    Some(TestDb {
        db,
        admin_url,
        name,
    })
}

struct World {
    db: TestDb,
    services: Services,
    alice: RequestContext,
}

/// Services over the database whose writes publish on `bus`, and Alice signed in (which
/// provisions the tenant and its KEK).
async fn world() -> Option<World> {
    let db = fresh_db().await?;
    let kms = Arc::new(FakeKms);
    let bus: Arc<dyn EventBus> = Arc::new(PgEventBus::new(&db.db));
    let uow = Arc::new(PgUnitOfWork::new(&db.db).with_bus(bus));
    let services = Services {
        uow: uow.clone(),
        authz: Arc::new(PgAuthz::new(&db.db)),
        blobs: Arc::new(FakeBlobStore::default()),
        keys: ContentKeys::new(kms.clone()),
        kms,
        audit: Arc::new(FakeAuditLog::default()),
        hooks: Arc::new(FakeHooks::default()),
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        relationships: Relationships::without_graph(uow),
        rate_limiter: Arc::new(PgRateLimiter::new(&db.db)),
        search: Arc::new(rustdrive_postgres::PgSearchIndex::new(&db.db)),
        schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        settings: Settings::default(),
    };
    let roles = BTreeSet::from([Role::Member]);
    let caller = Caller {
        org: OrgId::new("acme"),
        subject: SubjectId::new("alice"),
        roles: roles.clone(),
    };
    let tenant = Provisioner::new(&services, KmsKeyId("test-master".into()))
        .resolve(&caller)
        .await
        .unwrap();
    let alice = RequestContext {
        install_permissions: std::collections::BTreeSet::new(),
        tenant,
        subject: SubjectId::new("alice"),
        permissions: permissions_for(&roles),
        roles,
        scopes: BTreeSet::from([Scope::Read, Scope::Write]),
        request_id: None,
    };
    Some(World {
        db,
        services,
        alice,
    })
}

impl World {
    async fn issue(&self, kind: CredentialKind) -> CreatedAccessKey {
        let cmd = NewAccessKey {
            kind,
            label: "pg".into(),
            read_only: false,
            root: None,
            expires_at: None,
        };
        create_access_key(&self.services, &self.alice, cmd)
            .await
            .unwrap()
    }

    /// One s3/dav node: its own cache, following its own bus subscription. Unlike
    /// `RevocationFollower::run`, the subscription is open and the start-up resync (which
    /// drops the whole cache) done before this returns, so an entry cached afterwards can only
    /// be evicted by a revocation.
    async fn node(&self) -> (Arc<CredentialVerifier>, tokio::task::JoinHandle<()>) {
        let roles = Arc::new(FakeRoleDirectory::default());
        let settings = CredentialSettings {
            cache_ttl: Duration::from_mins(5),
            ..CredentialSettings::default()
        };
        let verifier = Arc::new(CredentialVerifier::new(&self.services, roles, settings));
        let bus = PgEventBus::new(&self.db.db);
        let mut wakeups = bus.subscribe().await.unwrap();
        let mut follower = verifier
            .revocation_follower(&ShardId::single())
            .expect("the verifier's shard");
        follower.on_wake(Wake::Resync).await.unwrap();
        let task = tokio::spawn(async move {
            // The bus owns the listener: it lives as long as the subscription is followed.
            let _bus = bus;
            while let Some(wake) = wakeups.next().await {
                follower.on_wake(wake).await.unwrap();
            }
        });
        (verifier, task)
    }

    /// Argon2id checks run so far, on every node (they share the services' counter).
    fn password_checks(&self) -> u64 {
        self.services.settings.links.password_checks.runs()
    }
}

fn presented(created: &CreatedAccessKey) -> Presented {
    Presented {
        key_id: created.credential.key_id.as_str().to_owned(),
        client_ip: None,
    }
}

#[tokio::test]
async fn the_store_passes_the_credential_store_contract() {
    let Some(w) = world().await else { return };
    // Whole seconds: the column keeps microseconds, the contract compares exactly.
    let now =
        Timestamp::from_unix_timestamp(time::OffsetDateTime::now_utc().unix_timestamp()).unwrap();
    contract::run(&*w.services.uow, w.alice.tenant, now).await;
}

#[tokio::test]
async fn secrets_never_reach_the_table_in_clear() {
    let Some(w) = world().await else { return };
    let s3 = w.issue(CredentialKind::S3).await;
    let dav = w.issue(CredentialKind::Webdav).await;
    let (sealed, version): (Vec<u8>, i32) =
        sqlx::query_as("SELECT secret_sealed, kek_version FROM access_keys WHERE key_id = $1")
            .bind(s3.credential.key_id.as_str())
            .fetch_one(w.db.db.pool())
            .await
            .unwrap();
    let plain = s3.secret.expose().as_bytes();
    assert!(!sealed.windows(plain.len()).any(|win| win == plain));
    assert_eq!(version, 1);
    let hash: String =
        sqlx::query_scalar("SELECT password_hash FROM access_keys WHERE key_id = $1")
            .bind(dav.credential.key_id.as_str())
            .fetch_one(w.db.db.pool())
            .await
            .unwrap();
    assert!(hash.starts_with("$argon2id$"), "{hash}");
    let rows: Vec<String> = sqlx::query_scalar("SELECT access_keys::text FROM access_keys")
        .fetch_all(w.db.db.pool())
        .await
        .unwrap();
    for row in rows {
        assert!(!row.contains(s3.secret.expose()) && !row.contains(dav.secret.expose()));
    }

    // Both still authenticate: the sealed secret opens, the hash verifies.
    let (node, _task) = w.node().await;
    let secret = node.s3_secret(&presented(&s3)).await.unwrap();
    assert_eq!(secret.expose(), s3.secret.expose());
    let principal = node.basic(&presented(&dav), &dav.secret).await.unwrap();
    assert_eq!(principal.ctx.tenant, w.alice.tenant);
}

#[tokio::test]
async fn a_key_revoked_on_one_node_is_refused_by_another() {
    let Some(w) = world().await else { return };
    let key = w.issue(CredentialKind::Webdav).await;
    let p = presented(&key);
    let (node_a, _a) = w.node().await;
    let (node_b, _b) = w.node().await;
    for node in [&node_a, &node_b] {
        node.basic(&p, &key.secret).await.unwrap();
        // Served from the node's cache from now on: no further Argon2id run.
        let runs = w.password_checks();
        node.basic(&p, &key.secret).await.unwrap();
        assert_eq!(w.password_checks(), runs, "cached before the revocation");
    }

    revoke_access_key(&w.services, &w.alice, &p.key_id)
        .await
        .unwrap();
    // LISTEN/NOTIFY delivers the wake-up within milliseconds; the decision-cache bound is 2 s.
    let refused = async {
        for node in [&node_a, &node_b] {
            loop {
                match node.basic(&p, &key.secret).await {
                    Err(e) if e.code() == ErrorCode::Unauthenticated => break,
                    _ => tokio::time::sleep(Duration::from_millis(10)).await,
                }
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(2), refused)
        .await
        .expect("both nodes refuse the revoked key within 2 s");
}
