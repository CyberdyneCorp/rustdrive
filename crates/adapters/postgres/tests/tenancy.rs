//! Tenancy, drives and the interim authorization rule against PostgreSQL (tasks 3.2, 3.3, 4.3).
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh, migrated database. The KMS is the in-memory fake.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;

use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::fakes::{FakeAuditLog, FakeBlobStore, FakeHooks, FakeKms};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::{access, drives};
use rustdrive_application::{ErrorCode, RequestContext, Services, Settings};
use rustdrive_domain::{
    Access, DriveRole, KekState, KekVersion, KeyRotation, OrgId, Role, RotationState, Scope,
    SubjectId, TenantId, TenantKek,
};
use rustdrive_postgres::{Database, DbSettings, PgAuthz, PgRateLimiter, PgUnitOfWork};
use sqlx::Connection;
use uuid::Uuid;

struct World {
    services: Services,
    provisioner: Provisioner,
    /// Last, so the database is dropped after everything holding its pool.
    db: TestDb,
}

async fn world() -> Option<World> {
    let db = fresh_db().await?;
    db.migrate().await.unwrap();
    let kms = Arc::new(FakeKms);
    let services = Services {
        uow: Arc::new(PgUnitOfWork::new(&db)),
        authz: Arc::new(PgAuthz::new(&db)),
        blobs: Arc::new(FakeBlobStore::default()),
        keys: rustdrive_application::content::ContentKeys::new(kms.clone()),
        kms,
        audit: Arc::new(FakeAuditLog::default()),
        hooks: Arc::new(FakeHooks::default()),
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        relationships: Relationships::without_graph(Arc::new(PgUnitOfWork::new(&db))),
        rate_limiter: Arc::new(PgRateLimiter::new(&db)),
        search: Arc::new(rustdrive_postgres::PgSearchIndex::new(&db)),
        schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        settings: Settings::default(),
    };
    let provisioner = Provisioner::new(&services, KmsKeyId("test-master".into()));
    Some(World {
        services,
        provisioner,
        db,
    })
}

impl World {
    async fn count(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql)
            .fetch_one(self.db.pool())
            .await
            .unwrap()
    }

    /// `(tenant, payload.target)` of every event of `kind`, in order.
    async fn events(&self, kind: &str) -> Vec<(Uuid, Option<String>)> {
        sqlx::query_as(
            "SELECT tenant_id, payload->>'target' FROM events WHERE kind = $1 ORDER BY seq",
        )
        .bind(kind)
        .fetch_all(self.db.pool())
        .await
        .unwrap()
    }

    /// Resolves `subject` of `org` the way the authenticator does, and returns its context.
    async fn sign_in(&self, org: &str, subject: &str, role: Role) -> RequestContext {
        let roles = BTreeSet::from([role]);
        let tenant = self
            .provisioner
            .resolve(&caller(org, subject, role))
            .await
            .unwrap();
        RequestContext {
            tenant,
            subject: SubjectId::new(subject),
            permissions: permissions_for(&roles),
            roles,
            scopes: BTreeSet::from([Scope::Read, Scope::Write]),
            request_id: None,
        }
    }
}

fn caller(org: &str, subject: &str, role: Role) -> Caller {
    Caller {
        org: OrgId::new(org),
        subject: SubjectId::new(subject),
        roles: BTreeSet::from([role]),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ten_concurrent_first_requests_create_one_tenant_and_one_personal_drive() {
    let Some(w) = world().await else { return };
    let alice = caller("acme", "alice", Role::Member);

    let tasks: Vec<_> = (0..10)
        .map(|_| {
            let (p, alice) = (w.provisioner.clone(), alice.clone());
            tokio::spawn(async move { p.resolve(&alice).await })
        })
        .collect();
    let mut tenants = BTreeSet::new();
    for task in tasks {
        tenants.insert(task.await.unwrap().unwrap());
    }

    assert_eq!(tenants.len(), 1, "every request resolves the same tenant");
    assert_eq!(w.count("SELECT count(*) FROM tenants").await, 1);
    assert_eq!(
        w.count("SELECT count(*) FROM tenant_keks WHERE state = 'active'")
            .await,
        1
    );
    assert_eq!(w.count("SELECT count(*) FROM drives").await, 1);
    assert_eq!(
        w.count("SELECT count(*) FROM nodes WHERE parent_id IS NULL")
            .await,
        1
    );
    assert_eq!(w.events("tenant.created").await.len(), 1);
    assert_eq!(w.events("drive.created").await.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ten_concurrent_new_users_share_one_tenant_and_get_one_drive_each() {
    let Some(w) = world().await else { return };

    let tasks: Vec<_> = (0..10)
        .map(|i| {
            let p = w.provisioner.clone();
            let c = caller("acme", &format!("user-{i}"), Role::Member);
            tokio::spawn(async move { p.resolve(&c).await })
        })
        .collect();
    for task in tasks {
        task.await.unwrap().unwrap();
    }

    assert_eq!(w.count("SELECT count(*) FROM tenants").await, 1);
    assert_eq!(
        w.count("SELECT count(*) FROM drives WHERE kind = 'personal'")
            .await,
        10
    );
}

#[tokio::test]
async fn the_stored_tenant_carries_wrapped_secrets_and_kek() {
    let Some(w) = world().await else { return };
    let ctx = w.sign_in("acme", "alice", Role::Member).await;

    let mut tx = w.services.uow.begin().await.unwrap();
    let tenant = tx.tenants().get(ctx.tenant).await.unwrap().unwrap();
    assert_eq!(tenant.org, OrgId::new("acme"));
    assert_eq!(tenant.kms_key_id, "test-master");
    assert_eq!(tenant.short_id.len(), 12);
    let wrapped = &tenant.convergence_secret_wrapped;
    assert!(wrapped.starts_with(b"fake:test-master:"));
    let kek = tx.tenants().active_kek(ctx.tenant).await.unwrap().unwrap();
    assert_eq!(kek.version, KekVersion::FIRST);
    let by_org = tx.tenants().find_by_org(&tenant.org).await.unwrap();
    assert_eq!(by_org.unwrap().id, tenant.id);
}

#[tokio::test]
async fn guests_get_no_personal_drive() {
    let Some(w) = world().await else { return };
    w.sign_in("acme", "gina", Role::Guest).await;
    assert_eq!(w.count("SELECT count(*) FROM tenants").await, 1);
    assert_eq!(w.count("SELECT count(*) FROM drives").await, 0);
}

#[tokio::test]
async fn another_users_drive_is_not_found_and_the_denial_is_recorded() {
    let Some(w) = world().await else { return };
    let alice = w.sign_in("acme", "alice", Role::Member).await;
    let bob = w.sign_in("acme", "bob", Role::Member).await;
    let mine = drives::list_drives(&w.services, &alice).await.unwrap();
    let drive = &mine[0].drive;

    let err = drives::get_drive(&w.services, &bob, drive.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let err = access::authorize_node(&w.services, &bob, drive.root, Access::Read)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);

    let denials = w.events("authz.denied").await;
    assert_eq!(
        denials,
        [
            (alice.tenant.as_uuid(), Some(drive.id.to_string())),
            (alice.tenant.as_uuid(), Some(drive.root.to_string())),
        ]
    );
    let audited = w
        .count("SELECT count(*) FROM events WHERE kind = 'authz.denied' AND audited")
        .await;
    assert_eq!(audited, 2);
}

#[tokio::test]
async fn another_tenants_drive_is_not_found_and_recorded_in_the_callers_tenant() {
    let Some(w) = world().await else { return };
    let alice = w.sign_in("acme", "alice", Role::Member).await;
    let mallory = w.sign_in("evil", "mallory", Role::Admin).await;
    let drive = drives::list_drives(&w.services, &alice).await.unwrap()[0]
        .drive
        .clone();

    let err = drives::get_drive(&w.services, &mallory, drive.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let err = drives::list_members(&w.services, &mallory, drive.id, &PageRequest::first(10))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    // Even a caller who names the right drive and subject cannot cross the tenant boundary.
    let mut spoof = alice.clone();
    spoof.tenant = mallory.tenant;
    let err = drives::get_drive(&w.services, &spoof, drive.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);

    let denials = w.events("authz.denied").await;
    assert_eq!(denials.len(), 3);
    assert!(denials.iter().all(|(t, _)| *t == mallory.tenant.as_uuid()));
}

#[tokio::test]
async fn shared_drives_and_membership() {
    let Some(w) = world().await else { return };
    let olga = w.sign_in("acme", "olga", Role::Member).await;
    let bob = w.sign_in("acme", "bob", Role::Member).await;
    let team = drives::create_shared_drive(&w.services, &olga, "Team".into())
        .await
        .unwrap()
        .drive;
    for (who, role) in [
        ("bob", DriveRole::Member),
        ("carol", DriveRole::Member),
        ("dave", DriveRole::Organizer),
    ] {
        drives::put_member(&w.services, &olga, team.id, SubjectId::new(who), role)
            .await
            .unwrap();
    }

    let listed = drives::list_drives(&w.services, &bob).await.unwrap();
    let access: Vec<_> = listed
        .iter()
        .map(|v| (v.drive.name.as_str(), v.access))
        .collect();
    assert_eq!(
        access,
        [("My Drive", Access::Manage), ("Team", Access::Write)]
    );
    let err = drives::rename_drive(&w.services, &bob, team.id, "Mine".into())
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);

    let mut seen = Vec::new();
    let mut page = PageRequest::first(2);
    loop {
        let p = drives::list_members(&w.services, &bob, team.id, &page)
            .await
            .unwrap();
        seen.extend(p.items.into_iter().map(|m| m.subject.as_str().to_owned()));
        match p.next {
            Some(c) => page = PageRequest::after(c, 2),
            None => break,
        }
    }
    assert_eq!(seen, ["bob", "carol", "dave", "olga"]);

    drives::remove_member(&w.services, &olga, team.id, &SubjectId::new("bob"))
        .await
        .unwrap();
    let err = drives::get_drive(&w.services, &bob, team.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let renamed = drives::rename_drive(&w.services, &olga, team.id, "Ops".into())
        .await
        .unwrap();
    assert_eq!(renamed.drive.name, "Ops");
}

#[tokio::test]
async fn shared_drive_create_without_permission_is_forbidden_and_creates_nothing() {
    let Some(w) = world().await else { return };
    let gina = w.sign_in("acme", "gina", Role::Guest).await;

    let err = drives::create_shared_drive(&w.services, &gina, "Team".into())
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::Forbidden);
    assert_eq!(w.count("SELECT count(*) FROM drives").await, 0);
    assert_eq!(w.events("authz.denied").await.len(), 1);
}

#[tokio::test]
async fn the_last_organizer_stays() {
    let Some(w) = world().await else { return };
    let olga = w.sign_in("acme", "olga", Role::Member).await;
    let team = drives::create_shared_drive(&w.services, &olga, "Team".into())
        .await
        .unwrap()
        .drive;
    let err = drives::remove_member(&w.services, &olga, team.id, &olga.subject)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
}

/// Regression: the `AuthzPort` check runs before the drive's row lock. An organizer demoted
/// while their membership change waits for that lock must be refused under the lock, not
/// allowed to grant `organizer` on the strength of the stale check.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_organizer_demoted_while_waiting_for_the_lock_is_refused() {
    let Some(w) = world().await else { return };
    let olga = w.sign_in("acme", "olga", Role::Member).await;
    let bob = w.sign_in("acme", "bob", Role::Member).await;
    let team = drives::create_shared_drive(&w.services, &olga, "Team".into())
        .await
        .unwrap()
        .drive;
    drives::put_member(
        &w.services,
        &olga,
        team.id,
        bob.subject.clone(),
        DriveRole::Organizer,
    )
    .await
    .unwrap();

    // Olga's concurrent change holds the drive's row lock while bob's request starts.
    let mut olgas = w.db.pool().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM drives WHERE id = $1 FOR UPDATE")
        .bind(team.id.as_uuid())
        .execute(&mut *olgas)
        .await
        .unwrap();
    let services = w.services.clone();
    let bobs = tokio::spawn(async move {
        let carol = SubjectId::new("carol");
        drives::put_member(&services, &bob, team.id, carol, DriveRole::Organizer).await
    });
    w.wait_for_a_lock_waiter().await;
    sqlx::query(
        "UPDATE drive_members SET role = 'member' WHERE drive_id = $1 AND subject_id = 'bob'",
    )
    .bind(team.id.as_uuid())
    .execute(&mut *olgas)
    .await
    .unwrap();
    olgas.commit().await.unwrap();

    let err = bobs.await.unwrap().unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    let carol = "SELECT count(*) FROM drive_members WHERE subject_id = 'carol'";
    assert_eq!(w.count(carol).await, 0);
    let denials = w.events("authz.denied").await;
    assert_eq!(
        denials,
        [(olga.tenant.as_uuid(), Some(team.id.to_string()))]
    );
}

impl World {
    /// Waits until a session of this database is blocked on a lock.
    async fn wait_for_a_lock_waiter(&self) {
        for _ in 0..500 {
            let waiting = self
                .count(
                    "SELECT count(*) FROM pg_stat_activity
                     WHERE datname = current_database() AND wait_event_type = 'Lock'",
                )
                .await;
            if waiting > 0 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("no request waited for the drive's row lock");
    }
}

#[tokio::test]
async fn kek_versions_and_rotations_round_trip() {
    let Some(w) = world().await else { return };
    let ctx = w.sign_in("acme", "alice", Role::Member).await;
    let tenant: TenantId = ctx.tenant;
    let mut tx = w.services.uow.begin().await.unwrap();
    let v1 = tx.tenants().active_kek(tenant).await.unwrap().unwrap();
    let v2 = TenantKek {
        version: KekVersion(2),
        ..v1.clone()
    };

    let err = tx.tenants().insert_kek(&v2).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict, "only one active KEK");
    drop(tx);
    let mut tx = w.services.uow.begin().await.unwrap();
    let repo = tx.tenants();
    repo.set_kek_state(tenant, KekVersion::FIRST, KekState::Retired)
        .await
        .unwrap();
    repo.insert_kek(&v2).await.unwrap();
    let rotation = KeyRotation {
        id: Uuid::now_v7(),
        tenant,
        from: KekVersion::FIRST,
        to: KekVersion(2),
        state: RotationState::Running,
        resume_after: None,
        rewrapped: 0,
        started_by: SubjectId::new("alice"),
        started_at: v1.created_at,
        finished_at: None,
        error: None,
    };
    repo.insert_rotation(&rotation).await.unwrap();
    let done = KeyRotation {
        state: RotationState::Completed,
        rewrapped: 7,
        finished_at: Some(v1.created_at),
        ..rotation.clone()
    };
    repo.update_rotation(&done).await.unwrap();
    assert_eq!(repo.latest_rotation(tenant).await.unwrap(), Some(done));
    repo.set_kek_state(tenant, KekVersion::FIRST, KekState::Destroyed)
        .await
        .unwrap();
    let destroyed = repo.kek(tenant, KekVersion::FIRST).await.unwrap().unwrap();
    assert_eq!(destroyed.wrapped, None);
    assert_eq!(
        repo.active_kek(tenant).await.unwrap().unwrap().version,
        KekVersion(2)
    );
    tx.commit().await.unwrap();
}

/// A fresh database, dropped again when the test ends (pass or fail).
struct TestDb {
    db: Database,
    admin_url: String,
    name: String,
}

impl std::ops::Deref for TestDb {
    type Target = Database;
    fn deref(&self) -> &Database {
        &self.db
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

async fn fresh_db() -> Option<TestDb> {
    // The clock alone collides when tests start in the same microsecond (macOS clock
    // resolution); the process id and a counter make the name unique.
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_tenancy_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    // `name` is `rd_tenancy_` plus digits and underscores, so interpolating it is safe.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    let (base, _) = admin_url.rsplit_once('/').unwrap();
    let db = Database::connect_lazy(&DbSettings {
        url: format!("{base}/{name}"),
        max_connections: 16,
    })
    .unwrap();
    let db = TestDb {
        db,
        admin_url,
        name,
    };
    Some(db)
}
