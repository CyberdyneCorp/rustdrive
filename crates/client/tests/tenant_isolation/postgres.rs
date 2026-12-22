//! The sweep's stack over PostgreSQL: repositories, authorization, audit log and tenant
//! provisioning are the real adapters in a fresh, migrated database; blobs and the KMS are the
//! in-memory fakes. Callers sign in the way the authenticator would, which provisions their
//! tenant and personal drive.

use std::collections::BTreeSet;
use std::sync::Arc;

use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::content::ContentKeys;
use rustdrive_application::fakes::{FakeAuthenticator, FakeBlobStore, FakeHooks, FakeKms};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::usecases::ai::testing as ai;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::{RequestContext, Services, Settings};
use rustdrive_domain::{OrgId, Permission, Role, Scope, SubjectId, TenantId};
use rustdrive_postgres::{Database, DbSettings, PgAuditLog, PgAuthz, PgRateLimiter, PgUnitOfWork};
use sqlx::Connection;
use uuid::Uuid;

use crate::seed::{chain_audit, dead_job};
use crate::support::serve;
use crate::{ADMIN_A, ALICE_A, ALICE_B, MALLORY_A, Stack};

pub(crate) struct PgStack {
    services: Services,
    tenant_a: TenantId,
    base: String,
    _db: DropDatabase,
}

impl PgStack {
    /// `None` when `RUSTDRIVE_TEST_DATABASE_URL` is unset.
    pub(crate) async fn new() -> Option<Self> {
        let (url, guard) = fresh_database().await?;
        let db = connect(&url);
        db.migrate().await.unwrap();
        // The rate limits live in the catalog (phase 8, T3), here inside the same database.
        rustdrive_postgres::catalog::CatalogDb::within(&db)
            .migrate()
            .await
            .unwrap();
        let uow = PgUnitOfWork::new(&db);
        let services = pg_services(&db, uow, Arc::new(FakeBlobStore::default()));
        let provisioner = Provisioner::new(&services, KmsKeyId("test-master".into()));

        let auth = FakeAuthenticator::default();
        let alice_a = sign_in(&provisioner, "org-a", "alice", Role::Member).await;
        let tenant_a = alice_a.tenant;
        auth.insert(ALICE_A, alice_a);
        auth.insert(
            ADMIN_A,
            sign_in(&provisioner, "org-a", "root", Role::Admin).await,
        );
        auth.insert(
            MALLORY_A,
            sign_in(&provisioner, "org-a", "mallory", Role::Member).await,
        );
        let alice_b = sign_in(&provisioner, "org-b", "alice", Role::Admin).await;
        assert_ne!(alice_b.tenant, tenant_a);
        auth.insert(ALICE_B, alice_b);

        let base = serve(services.clone(), auth).await;
        Some(Self {
            services,
            tenant_a,
            base,
            _db: guard,
        })
    }
}

impl Stack for PgStack {
    fn base(&self) -> &str {
        &self.base
    }

    fn tenant_a(&self) -> Uuid {
        self.tenant_a.as_uuid()
    }

    async fn seed_admin_data(&self) -> Uuid {
        let job = dead_job(&self.services, self.tenant_a).await;
        chain_audit(&self.services).await;
        job
    }
}

/// The real repositories, authorization, audit log and search over `db`, with `uow` as the
/// unit of work and the fake KMS and hooks.
pub(crate) fn pg_services(db: &Database, uow: PgUnitOfWork, blobs: Arc<FakeBlobStore>) -> Services {
    let kms = Arc::new(FakeKms);
    let mut settings = Settings::default();
    ai::turn_on(&mut settings);
    Services {
        uow: Arc::new(uow),
        authz: Arc::new(PgAuthz::new(db)),
        blobs,
        keys: ContentKeys::new(kms.clone()),
        kms,
        audit: Arc::new(PgAuditLog::new(db)),
        hooks: Arc::new(FakeHooks::default()),
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        relationships: Relationships::without_graph(Arc::new(PgUnitOfWork::new(db))),
        rate_limiter: Arc::new(PgRateLimiter::new(db)),
        search: Arc::new(rustdrive_postgres::PgSearchIndex::new(db)),
        schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        settings,
    }
}

/// Resolves `subject` of `org` as the authenticator does (provisioning the tenant and the
/// personal drive on first use) and returns its context; admins get every scope, and the
/// legal-hold permission, which only a token grants (retention R9).
pub(crate) async fn sign_in(
    provisioner: &Provisioner,
    org: &str,
    subject: &str,
    role: Role,
) -> RequestContext {
    let roles = BTreeSet::from([role]);
    let caller = Caller {
        org: OrgId::new(org),
        subject: SubjectId::new(subject),
        roles: roles.clone(),
    };
    let tenant = provisioner.resolve(&caller).await.unwrap();
    let scopes = match role {
        Role::Admin => Scope::ALL.into_iter().collect(),
        _ => BTreeSet::from([Scope::Read, Scope::Write]),
    };
    let mut permissions = permissions_for(&roles);
    if role == Role::Admin {
        permissions.insert(Permission::AdminLegalHold);
    }
    RequestContext {
        install_permissions: std::collections::BTreeSet::new(),
        tenant,
        subject: SubjectId::new(subject),
        permissions,
        roles,
        scopes,
        request_id: None,
    }
}

/// Drops the test database when the stack goes away, connections and all.
pub(crate) struct DropDatabase {
    admin_url: String,
    name: String,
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

/// Pool settings of a test database at `url`.
pub(crate) fn settings(url: &str) -> DbSettings {
    DbSettings {
        url: url.to_owned(),
        max_connections: 16,
    }
}

fn connect(url: &str) -> Database {
    Database::connect_lazy(&settings(url)).unwrap()
}

/// The URL of a fresh, empty database, dropped with the returned guard; `None` when
/// `RUSTDRIVE_TEST_DATABASE_URL` is unset.
pub(crate) async fn fresh_database() -> Option<(String, DropDatabase)> {
    // The clock alone collides when tests start in the same microsecond (macOS clock
    // resolution); the process id and a counter make the name unique.
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_isolation_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    // `name` is `rd_isolation_` plus digits and underscores, so interpolating it is safe.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    let (base, _) = admin_url.rsplit_once('/').unwrap();
    let url = format!("{base}/{name}");
    Some((url, DropDatabase { admin_url, name }))
}
