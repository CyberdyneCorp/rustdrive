//! Sharing against PostgreSQL: grants, the shared-with-me index, groups and the member
//! directory, with `RebacAuthz` over the in-memory graph that receives the deliveries.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh, migrated database, dropped afterwards.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::authz::RebacAuthz;
use rustdrive_application::fakes::{FakeAuditLog, FakeBlobStore, FakeHooks, FakeKms, FakeRebac};
use rustdrive_application::outbox::{DeliveryTiming, Relationships};
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::ports::{Decision, LookupPage, RebacError, RebacPort, ResourcePage};
use rustdrive_application::usecases::drives;
use rustdrive_application::usecases::sharing::grants::{self, NewGrant};
use rustdrive_application::usecases::sharing::groups;
use rustdrive_application::usecases::sharing::shared_with_me::shared_with_me;
use rustdrive_application::usecases::sharing::transfer::{Transfer, transfer_ownership};
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::tree::{self, CreateFolder};
use rustdrive_application::{AppError, ErrorCode, RequestContext, Services, Settings};
use rustdrive_domain::{
    Access, BulkCheck, Check, Grant, Lookup, Node, NodeId, OrgId, RelationshipBatch, Role, Scope,
    ShareRole, Subject, SubjectId, SubjectKind,
};
use rustdrive_postgres::{Database, DbSettings, PgAuthz, PgRateLimiter, PgUnitOfWork};
use sqlx::Connection;

const TIMING: DeliveryTiming = DeliveryTiming {
    write_timeout: Duration::from_millis(200),
    lease: Duration::from_millis(400),
};

const ORG: &str = "acme";

/// The graph, whose writes can be made to fail (an unreachable Pyloros) while its checks
/// still answer.
#[derive(Debug)]
struct Flaky {
    inner: Arc<FakeRebac>,
    writes_down: AtomicBool,
}

#[async_trait]
impl RebacPort for Flaky {
    async fn check(&self, check: &Check) -> Result<Decision, RebacError> {
        self.inner.check(check).await
    }

    async fn check_bulk(&self, checks: &BulkCheck) -> Result<Vec<Decision>, RebacError> {
        self.inner.check_bulk(checks).await
    }

    async fn lookup_resources(
        &self,
        lookup: &Lookup,
        page: &LookupPage,
    ) -> Result<ResourcePage, RebacError> {
        self.inner.lookup_resources(lookup, page).await
    }

    async fn write(&self, batch: &RelationshipBatch) -> Result<(), RebacError> {
        if self.writes_down.load(Ordering::SeqCst) {
            return Err(RebacError::Unavailable("timed out".into()));
        }
        self.inner.write(batch).await
    }
}

struct World {
    db: Database,
    services: Services,
    rebac: Arc<FakeRebac>,
    flaky: Arc<Flaky>,
    _drop: DropDatabase,
}

impl World {
    async fn new() -> Option<World> {
        let (db, drop) = fresh_db().await?;
        db.migrate().await.unwrap();
        let kms = Arc::new(FakeKms);
        let uow = Arc::new(PgUnitOfWork::new(&db));
        let rebac = Arc::new(FakeRebac::default());
        let flaky = Arc::new(Flaky {
            inner: rebac.clone(),
            writes_down: AtomicBool::new(false),
        });
        let authz = RebacAuthz::new(rebac.clone(), uow.clone(), Arc::new(PgAuthz::new(&db)));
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
            relationships: Relationships::new(flaky.clone(), uow, TIMING),
            rate_limiter: Arc::new(PgRateLimiter::new(&db)),
            search: Arc::new(rustdrive_postgres::PgSearchIndex::new(&db)),
            schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
            routes: rustdrive_application::tenancy::RoutingKeys::local(),
            settings: Settings::default(),
        };
        Some(World {
            db,
            services,
            rebac,
            flaky,
            _drop: drop,
        })
    }

    /// Signs `subject` in with `role` (recording them in the member directory) and makes them a
    /// member of the organization, as Pyloros knows it.
    async fn sign_in_as(&self, subject: &str, role: Role) -> RequestContext {
        let roles = BTreeSet::from([role]);
        let caller = Caller {
            org: OrgId::new(ORG),
            subject: SubjectId::new(subject),
            roles: roles.clone(),
        };
        let provisioner = Provisioner::new(&self.services, KmsKeyId("test-master".into()));
        let tenant = provisioner.resolve(&caller).await.unwrap();
        self.rebac
            .add_org_member(&OrgId::new(ORG), &SubjectId::new(subject));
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

    async fn sign_in(&self, subject: &str) -> RequestContext {
        self.sign_in_as(subject, Role::Member).await
    }

    async fn folder(&self, ctx: &RequestContext, name: &str) -> Node {
        let root = drives::list_drives(&self.services, ctx).await.unwrap()[0]
            .drive
            .root;
        let cmd = CreateFolder {
            parent: root,
            name: name.into(),
        };
        tree::create_folder(&self.services, ctx, cmd).await.unwrap()
    }

    async fn share(
        &self,
        ctx: &RequestContext,
        node: NodeId,
        subject: Subject,
        role: ShareRole,
    ) -> Result<Grant, AppError> {
        let cmd = NewGrant {
            node,
            subject,
            role,
        };
        grants::grant(&self.services, ctx, cmd).await
    }

    async fn access(&self, ctx: &RequestContext, node: NodeId) -> Option<Access> {
        self.services.authz.node_access(ctx, node).await.unwrap()
    }

    async fn count(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql)
            .fetch_one(self.db.pool())
            .await
            .unwrap()
    }

    /// `(kind, payload reason, audited, queued for the audit writer)` of every sharing event.
    async fn sharing_events(&self) -> Vec<(String, Option<String>, bool, bool)> {
        sqlx::query_as(
            r"SELECT e.kind, e.payload->>'reason', e.audited,
                     EXISTS (SELECT 1 FROM audit_pending p WHERE p.event_seq = e.seq)
              FROM events e
              WHERE e.kind LIKE 'permission.%' OR e.kind LIKE 'group.%'
              ORDER BY e.seq",
        )
        .fetch_all(self.db.pool())
        .await
        .unwrap()
    }
}

fn user(who: &str) -> Subject {
    Subject::User(SubjectId::new(who))
}

fn page() -> PageRequest {
    PageRequest::first(100)
}

#[tokio::test]
async fn grants_round_trip_are_recorded_and_audited() {
    let Some(w) = World::new().await else { return };
    let alice = w.sign_in("alice").await;
    let bob = w.sign_in("bob").await;
    let a = w.folder(&alice, "A").await;
    let inner = tree::create_folder(
        &w.services,
        &alice,
        CreateFolder {
            parent: a.id,
            name: "inner".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(w.access(&bob, a.id).await, None);

    let grant = w
        .share(&alice, a.id, user("bob"), ShareRole::Editor)
        .await
        .unwrap();
    assert_eq!(w.access(&bob, inner.id).await, Some(Access::Write));
    let err = w
        .share(&alice, a.id, user("bob"), ShareRole::Viewer)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict, "one grant per subject");

    let listed = grants::list(&w.services, &alice, inner.id, &page())
        .await
        .unwrap();
    assert_eq!(listed.items.len(), 1);
    assert_eq!(listed.items[0].grant, grant);
    assert_eq!(listed.items[0].inherited_from, Some(a.id));

    let viewer = grants::change_role(&w.services, &alice, a.id, grant.id, ShareRole::Viewer)
        .await
        .unwrap();
    assert_eq!(viewer.role, ShareRole::Viewer);
    assert_eq!(w.access(&bob, a.id).await, Some(Access::Read));
    grants::revoke(&w.services, &alice, a.id, grant.id)
        .await
        .unwrap();
    assert_eq!(w.access(&bob, a.id).await, None);
    assert_eq!(w.count("SELECT count(*) FROM permissions").await, 0);
    assert_eq!(w.count("SELECT count(*) FROM share_index").await, 0);

    let events = w.sharing_events().await;
    let kinds: Vec<&str> = events.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(
        kinds,
        ["permission.added", "permission.added", "permission.removed"],
        "a role change is recorded as the new grant"
    );
    assert!(events.iter().all(|e| e.2 && e.3), "audited: {events:?}");
}

#[tokio::test]
async fn a_grant_the_graph_does_not_take_is_503_and_leaves_no_rows() {
    let Some(w) = World::new().await else { return };
    let alice = w.sign_in("alice").await;
    let bob = w.sign_in("bob").await;
    let a = w.folder(&alice, "A").await;
    w.flaky.writes_down.store(true, Ordering::SeqCst);

    let err = w
        .share(&alice, a.id, user("bob"), ShareRole::Viewer)
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::Unavailable);
    assert_eq!(w.count("SELECT count(*) FROM permissions").await, 0);
    assert_eq!(w.count("SELECT count(*) FROM share_index").await, 0);
    assert_eq!(w.access(&bob, a.id).await, None);
    let events = w.sharing_events().await;
    let compensated: Vec<_> = events
        .iter()
        .map(|e| (e.0.as_str(), e.1.as_deref()))
        .collect();
    assert_eq!(
        compensated,
        [
            ("permission.added", None),
            ("permission.removed", Some("compensated"))
        ]
    );

    // Another folder: the relay still owes `A` the inverse of the write that may have landed,
    // and a later change of `A` would wait behind it.
    w.flaky.writes_down.store(false, Ordering::SeqCst);
    let b = w.folder(&alice, "B").await;
    let grant = w
        .share(&alice, b.id, user("bob"), ShareRole::Viewer)
        .await
        .unwrap();
    w.flaky.writes_down.store(true, Ordering::SeqCst);
    let err = grants::revoke(&w.services, &alice, b.id, grant.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    assert_eq!(w.count("SELECT count(*) FROM permissions").await, 1, "kept");
    assert_eq!(w.count("SELECT count(*) FROM share_index").await, 1, "kept");
    assert_eq!(w.access(&bob, b.id).await, Some(Access::Read));
}

/// A sharing change queued behind an older undelivered change to the same node (here the
/// inverse of a compensated grant, which the relay still owes) is in force on return or 503:
/// never a 2xx while the graph has not taken it.
#[tokio::test]
async fn a_change_behind_an_undelivered_one_waits_for_it_or_is_503() {
    let Some(w) = World::new().await else { return };
    let alice = w.sign_in("alice").await;
    let bob = w.sign_in("bob").await;
    let a = w.folder(&alice, "A").await;
    w.flaky.writes_down.store(true, Ordering::SeqCst);
    w.share(&alice, a.id, user("bob"), ShareRole::Viewer)
        .await
        .unwrap_err();
    w.flaky.writes_down.store(false, Ordering::SeqCst);

    // Nothing delivers the pending inverse: the grant waits out the lease, then is undone.
    let err = w
        .share(&alice, a.id, user("bob"), ShareRole::Viewer)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    assert_eq!(w.count("SELECT count(*) FROM permissions").await, 0);
    assert_eq!(w.count("SELECT count(*) FROM share_index").await, 0);

    // The relay delivers what is pending while the next grant waits: it is then in force.
    let owed = w
        .count("SELECT max(id) FROM relationship_outbox WHERE state = 'pending'")
        .await;
    let pool = w.db.pool().clone();
    let relay = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        sqlx::query(
            "UPDATE relationship_outbox SET state = 'delivered', delivered_at = now(),
                    lease_token = NULL, lease_until = NULL
             WHERE state = 'pending' AND id <= $1",
        )
        .bind(owed)
        .execute(&pool)
        .await
        .unwrap();
    });
    w.share(&alice, a.id, user("bob"), ShareRole::Viewer)
        .await
        .unwrap();
    relay.await.unwrap();
    assert_eq!(w.access(&bob, a.id).await, Some(Access::Read));
    assert_eq!(
        w.count("SELECT count(*) FROM relationship_outbox WHERE state = 'pending'")
            .await,
        0
    );
}

/// Shared-with-me reads each batch's nodes in one query; a quarantined node is left out.
#[tokio::test]
async fn nodes_are_read_in_bulk_without_quarantined_ones() {
    let Some(w) = World::new().await else { return };
    let alice = w.sign_in("alice").await;
    let a = w.folder(&alice, "A").await;
    let b = w.folder(&alice, "B").await;
    let mut tx = w.services.uow.begin().await.unwrap();
    tx.tree().quarantine(alice.tenant, b.id).await.unwrap();
    let missing = NodeId::from_uuid(uuid::Uuid::now_v7());

    let found = tx
        .tree()
        .get_many(alice.tenant, &[a.id, b.id, missing])
        .await
        .unwrap();

    assert_eq!(found.iter().map(|n| n.id).collect::<Vec<_>>(), [a.id]);
}

#[tokio::test]
async fn shared_with_me_lists_direct_group_and_org_shares_but_not_revoked_ones() {
    let Some(w) = World::new().await else { return };
    let admin = w.sign_in_as("root", Role::Admin).await;
    let alice = w.sign_in("alice").await;
    let bob = w.sign_in("bob").await;
    let group = groups::create_group(&w.services, &admin, "Team")
        .await
        .unwrap()
        .group;
    groups::add_member(&w.services, &admin, group.id, SubjectId::new("bob"))
        .await
        .unwrap();
    let direct = w.folder(&alice, "direct").await;
    let by_group = w.folder(&alice, "group").await;
    let by_org = w.folder(&alice, "org").await;
    let revoked = w.folder(&alice, "revoked").await;
    w.share(&alice, direct.id, user("bob"), ShareRole::Editor)
        .await
        .unwrap();
    w.share(
        &alice,
        by_group.id,
        Subject::Group(group.id),
        ShareRole::Viewer,
    )
    .await
    .unwrap();
    w.share(
        &alice,
        by_org.id,
        Subject::Org(OrgId::new(ORG)),
        ShareRole::Viewer,
    )
    .await
    .unwrap();
    let gone = w
        .share(&alice, revoked.id, user("bob"), ShareRole::Viewer)
        .await
        .unwrap();
    grants::revoke(&w.services, &alice, revoked.id, gone.id)
        .await
        .unwrap();

    let shared = shared_with_me(&w.services, &bob, &page()).await.unwrap();
    let seen: Vec<(NodeId, SubjectKind, ShareRole)> = shared
        .items
        .iter()
        .map(|s| (s.node.id, s.via, s.role))
        .collect();
    assert_eq!(
        seen,
        [
            (by_org.id, SubjectKind::Org, ShareRole::Viewer),
            (by_group.id, SubjectKind::Group, ShareRole::Viewer),
            (direct.id, SubjectKind::User, ShareRole::Editor),
        ],
        "newest share first"
    );
    assert!(!shared.truncated);
    assert_eq!(shared.next, None);

    let first = shared_with_me(&w.services, &bob, &PageRequest::first(2))
        .await
        .unwrap();
    assert_eq!(first.items.len(), 2);
    let rest = shared_with_me(
        &w.services,
        &bob,
        &PageRequest::after(first.next.clone().unwrap(), 2),
    )
    .await
    .unwrap();
    assert_eq!(rest.items.len(), 1);
    assert_eq!(rest.items[0].node.id, direct.id);

    groups::remove_member(&w.services, &admin, group.id, &SubjectId::new("bob"))
        .await
        .unwrap();
    let shared = shared_with_me(&w.services, &bob, &page()).await.unwrap();
    assert!(shared.items.iter().all(|s| s.node.id != by_group.id));
    let own = shared_with_me(&w.services, &alice, &page()).await.unwrap();
    assert!(
        own.items.is_empty(),
        "alice's own drive is not shared with her: {own:?}"
    );
}

#[tokio::test]
async fn groups_are_unique_per_tenant_and_deleting_one_ends_its_grants() {
    let Some(w) = World::new().await else { return };
    let admin = w.sign_in_as("root", Role::Admin).await;
    let alice = w.sign_in("alice").await;
    let bob = w.sign_in("bob").await;
    let team = groups::create_group(&w.services, &admin, "Team")
        .await
        .unwrap()
        .group;
    let err = groups::create_group(&w.services, &admin, "TEAM")
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
    for name in ["b", "a", "C"] {
        groups::create_group(&w.services, &admin, name)
            .await
            .unwrap();
    }
    for who in ["bob", "alice"] {
        groups::add_member(&w.services, &admin, team.id, SubjectId::new(who))
            .await
            .unwrap();
    }
    let err = groups::add_member(&w.services, &admin, team.id, SubjectId::new("mallory"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidSubject, "never signed in");

    let first = groups::list_groups(&w.services, &admin, &PageRequest::first(2))
        .await
        .unwrap();
    let rest = groups::list_groups(
        &w.services,
        &admin,
        &PageRequest::after(first.next.clone().unwrap(), 10),
    )
    .await
    .unwrap();
    let names: Vec<(String, u32)> = first
        .items
        .iter()
        .chain(&rest.items)
        .map(|g| (g.group.name.clone(), g.members))
        .collect();
    assert_eq!(
        names,
        [
            ("a".into(), 0),
            ("b".into(), 0),
            ("C".into(), 0),
            ("Team".into(), 2)
        ]
    );
    let members = groups::list_members(&w.services, &admin, team.id, &PageRequest::first(1))
        .await
        .unwrap();
    assert_eq!(members.items[0].subject, SubjectId::new("alice"));
    assert!(members.next.is_some());

    let a = w.folder(&alice, "A").await;
    w.share(&alice, a.id, Subject::Group(team.id), ShareRole::Editor)
        .await
        .unwrap();
    assert_eq!(w.access(&bob, a.id).await, Some(Access::Write));
    groups::delete_group(&w.services, &admin, team.id)
        .await
        .unwrap();
    assert_eq!(w.access(&bob, a.id).await, None);
    assert_eq!(w.count("SELECT count(*) FROM permissions").await, 0);
    assert_eq!(w.count("SELECT count(*) FROM share_index").await, 0);
    assert_eq!(w.count("SELECT count(*) FROM group_members").await, 0);
    let kinds: Vec<String> = w
        .sharing_events()
        .await
        .into_iter()
        .filter(|e| e.0 == "permission.removed" || e.0 == "group.deleted")
        .map(|e| format!("{}:{}", e.0, e.1.unwrap_or_default()))
        .collect();
    assert_eq!(
        kinds,
        ["permission.removed:group_deleted", "group.deleted:"]
    );
}

#[tokio::test]
async fn ownership_moves_and_the_last_owner_stays() {
    let Some(w) = World::new().await else { return };
    let alice = w.sign_in("alice").await;
    let bob = w.sign_in("bob").await;
    let a = w.folder(&alice, "A").await;

    let owner = transfer_ownership(
        &w.services,
        &alice,
        Transfer {
            node: a.id,
            new_owner: SubjectId::new("bob"),
            previous_owner_role: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(owner.role, ShareRole::Owner);
    let roles: Vec<(String, String)> =
        sqlx::query_as("SELECT subject_id, role FROM permissions ORDER BY subject_id")
            .fetch_all(w.db.pool())
            .await
            .unwrap();
    assert_eq!(
        roles,
        [
            ("alice".into(), "editor".into()),
            ("bob".into(), "owner".into())
        ]
    );
    assert_eq!(w.access(&bob, a.id).await, Some(Access::Manage));

    let err = grants::change_role(&w.services, &bob, a.id, owner.id, ShareRole::Editor)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::LastOwner);
    let err = grants::revoke(&w.services, &bob, a.id, owner.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::LastOwner);
    assert_eq!(
        w.count("SELECT count(*) FROM permissions WHERE role = 'owner'")
            .await,
        1
    );
}

#[tokio::test]
async fn only_users_of_the_tenant_can_be_granted() {
    let Some(w) = World::new().await else { return };
    let alice = w.sign_in("alice").await;
    let a = w.folder(&alice, "A").await;
    assert_eq!(
        w.count("SELECT count(*) FROM tenant_users WHERE subject_id = 'alice'")
            .await,
        1
    );

    let err = w
        .share(&alice, a.id, user("stranger"), ShareRole::Viewer)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidSubject);
    let err = w
        .share(
            &alice,
            a.id,
            Subject::Org(OrgId::new("other")),
            ShareRole::Viewer,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidSubject);
    let err = w
        .share(
            &alice,
            a.id,
            Subject::Org(OrgId::new(ORG)),
            ShareRole::Editor,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRoleForSubject);
    assert_eq!(w.count("SELECT count(*) FROM permissions").await, 0);
}

struct DropDatabase {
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

async fn fresh_db() -> Option<(Database, DropDatabase)> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_sharing_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed),
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    // `name` is `rd_sharing_` plus digits and underscores, so interpolating it is safe.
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
    Some((db, DropDatabase { admin_url, name }))
}
