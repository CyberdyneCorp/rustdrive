//! Metadata schemas against PostgreSQL: the `metadata_schemas` repository and the registration
//! use cases over it with the real `jsonschema` validator. The KMS and blob store are the
//! in-memory fakes.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database, dropped again afterwards.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;

use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::content::ContentKeys;
use rustdrive_application::fakes::{FakeAuditLog, FakeBlobStore, FakeHooks, FakeKms};
use rustdrive_application::metadata_schemas::JsonSchemaValidator;
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::usecases::drives;
use rustdrive_application::usecases::metadata_schemas::{
    get_schema, list_schemas, register_schema, validate_document,
};
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::{ErrorCode, RequestContext, Services, Settings};
use rustdrive_domain::metadata::MAX_DOC_BYTES;
use rustdrive_domain::{MetadataDoc, Namespace, OrgId, Permission, Role, Scope, SubjectId};
use rustdrive_postgres::{Database, DbSettings, PgAuthz, PgRateLimiter, PgUnitOfWork};
use serde_json::{Value, json};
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
        "rd_test_schemas_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    // `name` is letters, digits and underscores only, so interpolating it is safe. The collation
    // ignores punctuation at the first level, as glibc's `en_US.UTF-8` does, so a query that
    // orders namespaces without `COLLATE "C"` shows here whatever the server's default.
    let create = format!(
        "CREATE DATABASE {name} TEMPLATE template0 LOCALE_PROVIDER icu \
         ICU_LOCALE 'en-US-u-ka-shifted'"
    );
    sqlx::query(sqlx::AssertSqlSafe(create))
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

struct World {
    db: TestDb,
    services: Services,
    /// The tenant's admin, with every scope and permission.
    admin: RequestContext,
}

async fn world() -> Option<World> {
    let db = fresh_db().await?;
    let kms = Arc::new(FakeKms);
    let services = Services {
        uow: Arc::new(PgUnitOfWork::new(&db.db)),
        authz: Arc::new(PgAuthz::new(&db.db)),
        blobs: Arc::new(FakeBlobStore::default()),
        keys: ContentKeys::new(kms.clone()),
        kms,
        audit: Arc::new(FakeAuditLog::default()),
        hooks: Arc::new(FakeHooks::default()),
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        relationships: Relationships::without_graph(Arc::new(PgUnitOfWork::new(&db.db))),
        rate_limiter: Arc::new(PgRateLimiter::new(&db.db)),
        search: Arc::new(rustdrive_postgres::PgSearchIndex::new(&db.db)),
        schemas: Arc::new(JsonSchemaValidator::new()),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        settings: Settings::default(),
    };
    let admin = sign_in(&services, "acme", "root").await;
    Some(World {
        db,
        services,
        admin,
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
        scopes: Scope::ALL.into_iter().collect(),
        request_id: None,
    }
}

fn contract(statuses: &[&str]) -> Value {
    json!({
        "type": "object",
        "required": ["status"],
        "properties": {"status": {"enum": statuses}}
    })
}

#[tokio::test]
async fn registrations_are_versioned_per_namespace_and_tenant() {
    let Some(w) = world().await else { return };
    let s = &w.services;
    assert!(w.admin.has_permission(Permission::AdminMetadataSchemas));
    let v1 = register_schema(s, &w.admin, "legal.contract", contract(&["draft"]))
        .await
        .unwrap();
    let v2 = register_schema(
        s,
        &w.admin,
        "legal.contract",
        contract(&["draft", "signed"]),
    )
    .await
    .unwrap();
    register_schema(s, &w.admin, "ai.summary", json!({"type": "object"}))
        .await
        .unwrap();
    assert_eq!((v1.version, v2.version), (1, 2));

    let latest = get_schema(s, &w.admin, "legal.contract", None)
        .await
        .unwrap();
    assert_eq!(latest, v2);
    let first = get_schema(s, &w.admin, "legal.contract", Some(1))
        .await
        .unwrap();
    assert_eq!(first.schema, contract(&["draft"]));
    let err = get_schema(s, &w.admin, "legal.contract", Some(u32::MAX))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);

    // One page per namespace, the latest version of each.
    let page = list_schemas(s, &w.admin, &PageRequest::first(1))
        .await
        .unwrap();
    assert_eq!(page.items[0].namespace.as_str(), "ai.summary");
    let rest = PageRequest::after(page.next.unwrap(), 10);
    let page = list_schemas(s, &w.admin, &rest).await.unwrap();
    assert_eq!(page.items, [v2]);
    assert!(page.next.is_none());

    // Another tenant sees none of them and numbers its own from 1.
    let other = sign_in(s, "globex", "root").await;
    let page = list_schemas(s, &other, &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(page.items, []);
    let theirs = register_schema(s, &other, "legal.contract", json!({}))
        .await
        .unwrap();
    assert_eq!(theirs.version, 1);
    drop(w.db);
}

#[tokio::test]
async fn racing_registrations_never_share_a_version() {
    let Some(w) = world().await else { return };
    let uow = &w.services.uow;
    let ns = Namespace::parse("legal.contract").unwrap();
    let by = SubjectId::new("root");
    let at = time::OffsetDateTime::now_utc();
    let tenant = w.admin.tenant;

    let mut first = uow.begin().await.unwrap();
    let mut second = uow.begin().await.unwrap();
    let one = first
        .metadata_schemas()
        .register(tenant, &ns, &json!({}), &by, at)
        .await
        .unwrap();
    assert_eq!(one.version, 1);
    // The second insert waits on the first's unique key, then loses once it commits.
    let racing = tokio::spawn(async move {
        second
            .metadata_schemas()
            .register(tenant, &ns, &json!({}), &by, at)
            .await
    });
    wait_until_an_insert_waits_on_a_lock(&w.db).await;
    first.commit().await.unwrap();
    let err = racing.await.unwrap().unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
}

/// Polls until another backend's `INSERT INTO metadata_schemas` waits on a lock: the racing
/// registration has reached the first one's key.
async fn wait_until_an_insert_waits_on_a_lock(db: &TestDb) {
    let mut conn = sqlx::PgConnection::connect(&db_url(db)).await.unwrap();
    for _ in 0..500 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock'
               AND query LIKE 'INSERT INTO metadata_schemas%'",
        )
        .fetch_one(&mut conn)
        .await
        .unwrap();
        if waiting > 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the racing registration never waited on the first one");
}

/// Pages walk namespaces in byte order (`.` < `_` < letters), as the fake does, whatever the
/// database's collation: a locale collation would put `ab.c` before `a.z`.
#[tokio::test]
async fn schemas_are_listed_in_namespace_byte_order() {
    let Some(w) = world().await else { return };
    let s = &w.services;
    for namespace in ["ab.c", "a_b.c", "a.z"] {
        register_schema(s, &w.admin, namespace, json!({}))
            .await
            .unwrap();
        register_schema(s, &w.admin, namespace, json!({"type": "object"}))
            .await
            .unwrap();
    }
    let mut listed = Vec::new();
    let mut page = PageRequest::first(1);
    loop {
        let found = list_schemas(s, &w.admin, &page).await.unwrap();
        listed.extend(
            found
                .items
                .into_iter()
                .map(|s| (s.namespace.to_string(), s.version)),
        );
        match found.next {
            Some(next) => page = PageRequest::after(next, 1),
            None => break,
        }
    }
    let expected = [("a.z", 2), ("a_b.c", 2), ("ab.c", 2)].map(|(n, v)| (n.to_owned(), v));
    assert_eq!(listed, expected);
}

/// Task 2.3 on PostgreSQL: a stored document keeps the schema version it was validated
/// against when a new version is registered (the composite foreign key holds it in place).
#[tokio::test]
async fn documents_keep_their_schema_version() {
    let Some(w) = world().await else { return };
    let s = &w.services;
    let tenant = w.admin.tenant;
    let ns = Namespace::parse("legal.contract").unwrap();
    let root = drives::list_drives(s, &w.admin).await.unwrap()[0]
        .drive
        .root;
    register_schema(s, &w.admin, ns.as_str(), contract(&["draft"]))
        .await
        .unwrap();

    let draft = MetadataDoc::parse(json!({"status": "draft"}), MAX_DOC_BYTES).unwrap();
    let mut tx = s.uow.begin().await.unwrap();
    let version = validate_document(s, tx.as_mut(), tenant, &ns, &draft)
        .await
        .unwrap();
    assert_eq!(version, Some(1));
    tx.commit().await.unwrap();
    // The metadata repository is W2-METADATA's: the row is written directly here.
    let mut conn = sqlx::PgConnection::connect(&db_url(&w.db)).await.unwrap();
    sqlx::query(
        "INSERT INTO metadata (tenant_id, node_id, namespace, doc, schema_version, updated_by)
         VALUES ($1, $2, $3, $4, $5, 'root')",
    )
    .bind(tenant.as_uuid())
    .bind(root.as_uuid())
    .bind(ns.as_str())
    .bind(draft.clone().into_value())
    .bind(version.map(|v| i32::try_from(v).unwrap()))
    .execute(&mut conn)
    .await
    .unwrap();

    register_schema(s, &w.admin, ns.as_str(), contract(&["signed"]))
        .await
        .unwrap();
    let stored: Option<i32> = sqlx::query_scalar(
        "SELECT schema_version FROM metadata WHERE tenant_id = $1 AND node_id = $2",
    )
    .bind(tenant.as_uuid())
    .bind(root.as_uuid())
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(stored, Some(1));

    // The next write is held to version 2.
    let mut tx = s.uow.begin().await.unwrap();
    let err = validate_document(s, tx.as_mut(), tenant, &ns, &draft)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::SchemaViolation);
}

fn db_url(db: &TestDb) -> String {
    let (base, _) = db.admin_url.rsplit_once('/').unwrap();
    format!("{base}/{}", db.name)
}
