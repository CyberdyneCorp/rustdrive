//! Hook components, bindings and runs against PostgreSQL (task 5.1, decision C19 of phase 5):
//! versions per name and their bytes, keyset pages in each listing's order, the enabled
//! bindings of a trigger in run order with their component, a filter folder's deletion
//! removing its bindings, a deleted binding leaving its runs, the post-commit `completed`
//! check, the retention sweep across tenants, and tenant scoping throughout.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database, dropped again afterwards.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::content::ContentKeys;
use rustdrive_application::fakes::{FakeAuditLog, FakeBlobStore, FakeHooks, FakeKms};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::{drives, tree};
use rustdrive_application::{ErrorCode, RequestContext, Services, Settings, UnitOfWork};
use rustdrive_domain::{
    HookBinding, HookBindingId, HookComponent, HookComponentId, HookFilter, HookName, HookRunId,
    HookRunRecord, HookTrigger, NodeId, OrgId, Role, RunOutcome, Scope, SubjectId, TenantId,
    Timestamp, VersionId,
};
use rustdrive_postgres::{Database, DbSettings, PgAuthz, PgRateLimiter, PgUnitOfWork};
use sqlx::Connection;
use uuid::Uuid;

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
        "rd_test_hook_repos_{}_{}_{}",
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
        max_connections: 4,
    })
    .unwrap();
    db.migrate().await.unwrap();
    Some(TestDb {
        db,
        admin_url,
        name,
    })
}

/// Two tenants, the first with a folder `Hooks` in its admin's drive.
struct World {
    db: TestDb,
    uow: Arc<dyn UnitOfWork>,
    acme: TenantId,
    globex: TenantId,
    folder: NodeId,
}

async fn world() -> Option<World> {
    let db = fresh_db().await?;
    let kms = Arc::new(FakeKms);
    let uow: Arc<dyn UnitOfWork> = Arc::new(PgUnitOfWork::new(&db.db));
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
        relationships: Relationships::without_graph(uow.clone()),
        rate_limiter: Arc::new(PgRateLimiter::new(&db.db)),
        search: Arc::new(rustdrive_postgres::PgSearchIndex::new(&db.db)),
        schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        settings: Settings::default(),
    };
    let admin = sign_in(&services, "acme", "root").await;
    let globex = sign_in(&services, "globex", "root").await.tenant;
    let root = drives::list_drives(&services, &admin).await.unwrap()[0]
        .drive
        .root;
    let cmd = tree::CreateFolder {
        parent: root,
        name: "Hooks".into(),
    };
    let folder = tree::create_folder(&services, &admin, cmd).await.unwrap();
    Some(World {
        db,
        uow,
        acme: admin.tenant,
        globex,
        folder: folder.id,
    })
}

async fn sign_in(services: &Services, org: &str, subject: &str) -> RequestContext {
    let roles = BTreeSet::from([Role::Admin]);
    let caller = Caller {
        org: OrgId::new(org),
        subject: SubjectId::new(subject),
        roles: roles.clone(),
    };
    let tenant = Provisioner::new(services, KmsKeyId("test-master".into()))
        .resolve(&caller)
        .await
        .unwrap();
    RequestContext {
        install_permissions: std::collections::BTreeSet::new(),
        tenant,
        subject: SubjectId::new(subject),
        permissions: permissions_for(&roles),
        roles,
        scopes: BTreeSet::from([Scope::Read, Scope::Write, Scope::Admin]),
        request_id: None,
    }
}

/// Database timestamps keep microseconds.
fn now() -> Timestamp {
    let at = Timestamp::now_utc();
    at.replace_nanosecond(at.nanosecond() / 1000 * 1000)
        .unwrap()
}

fn component(tenant: TenantId, name: &str, version: u32) -> HookComponent {
    HookComponent {
        id: HookComponentId::from_uuid(Uuid::now_v7()),
        tenant,
        name: HookName::parse(name).unwrap(),
        version,
        sha256: format!("{version:064x}"),
        wit_version: "0.1.0".into(),
        size: 4,
        created_by: SubjectId::new("root"),
        created_at: now(),
    }
}

fn binding(component: &HookComponent, trigger: HookTrigger, priority: i32) -> HookBinding {
    HookBinding {
        id: HookBindingId::from_uuid(Uuid::now_v7()),
        tenant: component.tenant,
        component: component.id,
        trigger,
        filter: HookFilter::default(),
        priority,
        enabled: true,
        fail_open: false,
        created_at: now(),
        updated_at: now(),
    }
}

fn run(component: &HookComponent, at: Timestamp) -> HookRunRecord {
    HookRunRecord {
        id: HookRunId::from_uuid(Uuid::now_v7()),
        tenant: component.tenant,
        binding: None,
        component: component.id,
        trigger: HookTrigger::Test,
        node: None,
        version: None,
        outcome: RunOutcome::Accepted,
        reason: None,
        fuel: 12,
        duration_ms: 3,
        error: None,
        at,
    }
}

impl World {
    async fn insert_component(&self, c: &HookComponent) {
        let mut tx = self.uow.begin().await.unwrap();
        tx.hook_components().insert(c, b"\0asm").await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn insert_binding(&self, b: &HookBinding) {
        let mut tx = self.uow.begin().await.unwrap();
        tx.hook_bindings().insert(b).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn insert_run(&self, r: &HookRunRecord) {
        let mut tx = self.uow.begin().await.unwrap();
        tx.hook_runs().insert(r).await.unwrap();
        tx.commit().await.unwrap();
    }
}

#[tokio::test]
async fn components_are_versioned_per_name_with_their_bytes() {
    let Some(w) = world().await else { return };
    let name = HookName::parse("exif_extractor").unwrap();
    let mut tx = w.uow.begin().await.unwrap();
    assert_eq!(
        tx.hook_components()
            .next_version(w.acme, &name)
            .await
            .unwrap(),
        1
    );
    drop(tx);
    let v1 = component(w.acme, "exif_extractor", 1);
    let v2 = component(w.acme, "exif_extractor", 2);
    let pdf = component(w.acme, "pdf_text", 1);
    let theirs = component(w.globex, "exif_extractor", 1);
    for c in [&v2, &pdf, &v1, &theirs] {
        w.insert_component(c).await;
    }

    let mut tx = w.uow.begin().await.unwrap();
    let repo = tx.hook_components();
    assert_eq!(repo.next_version(w.acme, &name).await.unwrap(), 3);
    assert_eq!(repo.next_version(w.globex, &name).await.unwrap(), 2);
    assert_eq!(repo.get(w.acme, v1.id).await.unwrap(), Some(v1.clone()));
    assert_eq!(
        repo.get(w.globex, v1.id).await.unwrap(),
        None,
        "tenant scoped"
    );
    assert_eq!(repo.wasm(w.acme, v1.id).await.unwrap().unwrap(), "\0asm");
    assert_eq!(repo.wasm(w.globex, v1.id).await.unwrap(), None);
    let taken = component(w.acme, "exif_extractor", 2);
    let err = repo.insert(&taken, b"x").await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict, "a version is taken once");
    drop(tx);

    let mut tx = w.uow.begin().await.unwrap();
    let first = tx
        .hook_components()
        .list(w.acme, &PageRequest::first(2))
        .await
        .unwrap();
    assert_eq!(first.items, [v1.clone(), v2.clone()]);
    let rest = PageRequest::after(first.next.unwrap(), 2);
    let rest = tx.hook_components().list(w.acme, &rest).await.unwrap();
    assert_eq!((rest.items, rest.next), (vec![pdf], None));
    drop(w.db);
}

#[tokio::test]
async fn bindings_list_in_trigger_priority_order_and_the_enabled_ones_run_in_order() {
    let Some(w) = world().await else { return };
    let scan = component(w.acme, "scan", 1);
    let exif = component(w.acme, "exif_extractor", 1);
    w.insert_component(&scan).await;
    w.insert_component(&exif).await;
    let post = binding(&exif, HookTrigger::PostCommit, -5);
    let late = binding(&scan, HookTrigger::PreCommit, 10);
    let mut early = binding(&scan, HookTrigger::PreCommit, 1);
    early.filter = HookFilter {
        folder: Some(w.folder),
        mime_types: vec!["application/pdf".into(), "image/*".into()],
        min_size: Some(1),
        max_size: Some(1 << 40),
    };
    early.fail_open = true;
    let mut off = binding(&scan, HookTrigger::PreCommit, 0);
    off.enabled = false;
    for b in [&post, &late, &early, &off] {
        w.insert_binding(b).await;
    }

    let mut tx = w.uow.begin().await.unwrap();
    let repo = tx.hook_bindings();
    assert_eq!(
        repo.get(w.acme, early.id).await.unwrap(),
        Some(early.clone())
    );
    assert_eq!(repo.get(w.globex, early.id).await.unwrap(), None);
    let mut seen = Vec::new();
    let mut page = PageRequest::first(3);
    loop {
        let got = repo.list(w.acme, &page).await.unwrap();
        seen.extend(got.items.iter().map(|b| b.id));
        match got.next {
            Some(next) => page = PageRequest::after(next, 3),
            None => break,
        }
    }
    assert_eq!(
        seen,
        [off.id, early.id, late.id, post.id],
        "pre-commit first"
    );

    let pre = repo.enabled(w.acme, HookTrigger::PreCommit).await.unwrap();
    let order: Vec<_> = pre.iter().map(|h| h.binding.id).collect();
    assert_eq!(order, [early.id, late.id], "enabled only, by priority");
    assert_eq!(pre[0].component, scan);
    assert_eq!(pre[0].binding, early);
    assert!(
        repo.any_enabled(w.acme, HookTrigger::PostCommit)
            .await
            .unwrap()
    );
    assert!(
        !repo
            .any_enabled(w.globex, HookTrigger::PreCommit)
            .await
            .unwrap()
    );
    assert_eq!(
        repo.enabled(w.globex, HookTrigger::PreCommit)
            .await
            .unwrap()
            .len(),
        0
    );
    drop(tx);
    drop(w.db);
}

#[tokio::test]
async fn bindings_update_delete_and_follow_their_folder() {
    let Some(w) = world().await else { return };
    let v1 = component(w.acme, "scan", 1);
    let v2 = component(w.acme, "scan", 2);
    w.insert_component(&v1).await;
    w.insert_component(&v2).await;
    let kept = binding(&v1, HookTrigger::PreCommit, 0);
    let mut foldered = binding(&v1, HookTrigger::PostCommit, 0);
    foldered.filter.folder = Some(w.folder);
    w.insert_binding(&kept).await;
    w.insert_binding(&foldered).await;

    let mut tx = w.uow.begin().await.unwrap();
    let mut changed = tx
        .hook_bindings()
        .get_for_update(w.acme, kept.id)
        .await
        .unwrap()
        .unwrap();
    changed.component = v2.id;
    changed.enabled = false;
    changed.priority = 7;
    changed.filter.mime_types = vec!["text/plain".into()];
    changed.updated_at = now() + Duration::from_secs(1);
    assert!(tx.hook_bindings().update(&changed).await.unwrap());
    let mut theirs = changed.clone();
    theirs.tenant = w.globex;
    assert!(!tx.hook_bindings().update(&theirs).await.unwrap());
    tx.commit().await.unwrap();
    let mut tx = w.uow.begin().await.unwrap();
    assert_eq!(
        tx.hook_bindings().get(w.acme, kept.id).await.unwrap(),
        Some(changed)
    );
    assert!(!tx.hook_bindings().delete(w.globex, kept.id).await.unwrap());
    assert!(tx.hook_bindings().delete(w.acme, kept.id).await.unwrap());
    assert!(!tx.hook_bindings().delete(w.acme, kept.id).await.unwrap());
    tx.commit().await.unwrap();

    // Deleting the filter folder deletes its bindings.
    let pool = w.db.db.pool();
    sqlx::query("DELETE FROM nodes WHERE id = $1")
        .bind(w.folder.as_uuid())
        .execute(pool)
        .await
        .unwrap();
    let mut tx = w.uow.begin().await.unwrap();
    assert_eq!(
        tx.hook_bindings().get(w.acme, foldered.id).await.unwrap(),
        None
    );
    drop(tx);
    drop(w.db);
}

#[tokio::test]
async fn runs_list_newest_first_outlive_their_binding_and_answer_completed() {
    let Some(w) = world().await else { return };
    let scan = component(w.acme, "scan", 1);
    w.insert_component(&scan).await;
    let bound = binding(&scan, HookTrigger::PostCommit, 0);
    w.insert_binding(&bound).await;
    let base = now();
    let version = VersionId::from_uuid(Uuid::now_v7());
    let mut runs = Vec::new();
    for n in 0..5u64 {
        let mut r = run(&scan, base + Duration::from_secs(n));
        r.fuel = n;
        if n == 4 {
            r.binding = Some(bound.id);
            r.trigger = HookTrigger::PostCommit;
            r.node = Some(NodeId::from_uuid(Uuid::now_v7()));
            r.version = Some(version);
            r.outcome = RunOutcome::Completed;
            r.reason = Some("done".into());
            r.error = Some("none".into());
        }
        w.insert_run(&r).await;
        runs.push(r);
    }

    let mut tx = w.uow.begin().await.unwrap();
    let repo = tx.hook_runs();
    let first = repo
        .list(w.acme, scan.id, &PageRequest::first(3))
        .await
        .unwrap();
    assert_eq!(
        first.items,
        [runs[4].clone(), runs[3].clone(), runs[2].clone()]
    );
    let rest = PageRequest::after(first.next.unwrap(), 3);
    let rest = repo.list(w.acme, scan.id, &rest).await.unwrap();
    assert_eq!(rest.items, [runs[1].clone(), runs[0].clone()]);
    assert!(rest.next.is_none());
    let none = repo
        .list(w.globex, scan.id, &PageRequest::first(3))
        .await
        .unwrap();
    assert_eq!(none.items.len(), 0, "tenant scoped");
    assert!(repo.completed(w.acme, version, bound.id).await.unwrap());
    let other = VersionId::from_uuid(Uuid::now_v7());
    assert!(!repo.completed(w.acme, other, bound.id).await.unwrap());
    assert!(tx.hook_bindings().delete(w.acme, bound.id).await.unwrap());
    tx.commit().await.unwrap();

    let mut tx = w.uow.begin().await.unwrap();
    let after = tx
        .hook_runs()
        .list(w.acme, scan.id, &PageRequest::first(1))
        .await
        .unwrap();
    assert_eq!(after.items[0].id, runs[4].id, "the run stays");
    assert_eq!(after.items[0].binding, None, "without its binding");
    drop(tx);
    drop(w.db);
}

#[tokio::test]
async fn the_retention_sweep_deletes_old_runs_of_every_tenant_in_batches() {
    let Some(w) = world().await else { return };
    let ours = component(w.acme, "scan", 1);
    let theirs = component(w.globex, "scan", 1);
    w.insert_component(&ours).await;
    w.insert_component(&theirs).await;
    let old = now() - Duration::from_hours(24 * 40);
    for c in [&ours, &ours, &theirs] {
        w.insert_run(&run(c, old)).await;
    }
    let recent = run(&ours, now());
    w.insert_run(&recent).await;

    let cutoff = now() - Duration::from_hours(24 * 30);
    let mut tx = w.uow.begin().await.unwrap();
    assert_eq!(tx.hook_runs().delete_before(cutoff, 2).await.unwrap(), 2);
    assert_eq!(tx.hook_runs().delete_before(cutoff, 2).await.unwrap(), 1);
    assert_eq!(tx.hook_runs().delete_before(cutoff, 2).await.unwrap(), 0);
    let left = tx
        .hook_runs()
        .list(w.acme, ours.id, &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(left.items, [recent]);
    tx.commit().await.unwrap();
    drop(w.db);
}
