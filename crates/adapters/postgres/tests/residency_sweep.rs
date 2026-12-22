//! The residency sweep (phase 8, W2-RESIDENCY, task 4.2; decision T5): shard-bound work leaves
//! alone a tenant this shard does not hold.
//!
//! Tenant X gets every kind of row a singleton or job claim acts on: trash past retention, a
//! version past its policy, a quarantined file, expired uploads, DAV locks, S3 multipart uploads, parts and orphans, old
//! events, webhook deliveries and hook runs, expired idempotency keys and confirmation tokens,
//! orphaned IPFS pins and Arweave archives, a published IPFS site, anchoring on, insights of a
//! withdrawn consent, a
//! zero-refcount blob past the grace period, a blob being collected, an orphan object, pending
//! and delivered outbox entries, unchained audited events and queued, running and dead jobs of
//! every kind. Then X is set `importing`, `departed` and `fenced` in turn; each time every
//! registered singleton ticks once, every kind is claimed once, the audit writer ticks and the
//! idempotency purge runs. X's rows (a checksum per table), the blob store and the IPFS node's
//! IPNS records must not change, except that under `fenced` the drain tasks finish X's pending
//! work: the audit writer chains, the webhook dispatcher dispatches and the outbox relay
//! delivers. Back to `active`, the same run must succeed, claim every kind, and change X's
//! rows, objects and IPNS record task by task, so the seed did give every task work.
//!
//! A second test fences X between a singleton's listing and its write (a singleton that lists
//! in one transaction and writes each item in another): the write passes the tenant gate and
//! is refused. A third checks that the change readers of every API process (the decision-cache
//! invalidator, the revocation follower) still see a tenant that moved away, and never wait
//! for a move's fence.
//!
//! The registry is the worker's (`residency_sweep.txt` lists it; the binary's
//! `wiring::jobs` tests fail when the worker registers a singleton or kind missing there).
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role that may create databases); skipped otherwise.
//! The test runs in its own fresh database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU16;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use rustdrive_application::audit::verify::DEFAULT_SIGNING_KEY;
use rustdrive_application::audit::{
    AuditVerifyProgress, AuditWriter, Broken, CheckpointPolicy, PeriodicVerify,
    PeriodicVerifyPorts, VerifyFailures, VerifyPolicy, VerifyProgress, WriterSettings,
};
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::confirmations::ConfirmationPurge;
use rustdrive_application::content::ContentKeys;
use rustdrive_application::content::gc::{BlobGc, BlobReconcile, GcDeps, GcMode, GcSettings};
use rustdrive_application::fakes::{
    FakeArweave, FakeBlobStore, FakeClock, FakeHooks, FakeIpfs, FakeKms, FakeRebac,
    FakeSingletonLock,
};
use rustdrive_application::jobs::testing::RecordingHandler;
use rustdrive_application::jobs::{JobRegistry, SingletonRunner, SingletonTask};
use rustdrive_application::outbox::{
    DeliveryTiming, OutboxPrune, OutboxRelay, RebacBackfill, Relationships,
};
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::job_queue::{Claim, KindLimit};
use rustdrive_application::ports::kms::{KeyMaterial, KmsKeyId};
use rustdrive_application::ports::{BlobStore, Clock, IpfsPort};
use rustdrive_application::publishing::Publishing;
use rustdrive_application::quota::{
    OperatorPlans, PlanSync, ReconcileSettings, SyncSettings, UsageReconcile,
};
use rustdrive_application::usecases::ai::AiSweep;
use rustdrive_application::usecases::anchoring::{AnchorPorts, AnchorScan, AnchorSettings};
use rustdrive_application::usecases::arweave::reconcile::ArchiveReconcile;
use rustdrive_application::usecases::arweave::upload::ArchiveJobPorts;
use rustdrive_application::usecases::changes::purge::EventPurge;
use rustdrive_application::usecases::dav_locks::LockSweep;
use rustdrive_application::usecases::hooks::retention::RunRetention;
use rustdrive_application::usecases::ipfs::pin::IpfsJobPorts;
use rustdrive_application::usecases::ipfs::sweep::OrphanSweep;
use rustdrive_application::usecases::s3_multipart::MultipartExpiry;
use rustdrive_application::usecases::sites::build::{SiteBuildSettings, SiteJobPorts};
use rustdrive_application::usecases::sites::ipns::{IpnsRepublish, key_name};
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::tree::{
    CreateFolder, TrashPurge, create_folder, delete_node, trash_node,
};
use rustdrive_application::usecases::upload::{
    CreateUpload, SimpleUpload, UploadExpiry, create_upload, simple_upload, target_from,
};
use rustdrive_application::usecases::versions::VersionPrune;
use rustdrive_application::usecases::virus_scan::QuarantineSweep;
use rustdrive_application::usecases::webhooks::dispatch::Dispatcher;
use rustdrive_application::usecases::webhooks::retention::DeliveryRetention;
use rustdrive_application::{AppError, RequestContext, Services, Settings, Tx, UnitOfWork};
use rustdrive_domain::{EventKind, EventSeq, IpnsName, NodeId, OrgId, Role, Scope, SiteId};
use rustdrive_domain::{SubjectId, TenantId, UploadTarget};
use rustdrive_postgres::{
    Database, DbSettings, PgAuditLog, PgAuditVerifyProgress, PgAuthz, PgBlobHolds, PgRateLimiter,
    PgSearchIndex, PgUnitOfWork, PgUsageReconcileReader,
};
use sqlx::types::time::OffsetDateTime;
use sqlx::{Connection, PgPool};
use uuid::Uuid;

const DAY: Duration = Duration::from_hours(24);
const SECOND: Duration = Duration::from_secs(1);

/// The singletons and kinds the worker registers, shared with the binary's test.
const SWEPT: &str = include_str!("residency_sweep.txt");

/// The tables a drain task may change while the tenant is `fenced` (`events`: the relay's
/// hidden `relationships.delivered`).
const DRAINED: [&str; 6] = [
    "events",
    "audit_log",
    "audit_checkpoints",
    "audit_pending",
    "webhook_deliveries",
    "relationship_outbox",
];

#[tokio::test]
async fn shard_bound_work_leaves_a_tenant_the_shard_does_not_hold_alone() {
    let Some(db) = TestDb::migrated().await else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is not set");
        return;
    };
    let world = World::new(&db.db);
    let x = world.seed().await;
    let sweep = Sweep::new(&world);
    sweep.assert_covers_the_worker();
    // Everything the seed dated is past every retention, grace period and lease.
    world.clock.advance(400 * DAY);
    // X's chain gets a signed checkpoint (work for the anchor scan); a later deletion leaves
    // an audited event for the writer to chain under `fenced`.
    sweep.writer.tick().await.unwrap();
    x.delete_a_folder(&world).await;

    for state in ["importing", "departed"] {
        set_residency(world.pool(), x.tenant, state).await;
        let before = x.snapshot(&world).await;
        sweep.run(&world, Expect::Refused).await;
        let changed = before.changed(&x.snapshot(&world).await);
        assert!(changed.is_empty(), "{state}: X's {changed:?} changed");
        assert!(
            x.ipns_record(&world).is_none(),
            "{state}: X's site republished"
        );
    }

    // The dispatcher passed X's events while X was not here; they are X's pending work now.
    dispatch_from_the_start(world.pool()).await;
    set_residency(world.pool(), x.tenant, "fenced").await;
    let before = x.snapshot(&world).await;
    let jobs_before = x.jobs(&world).await;
    sweep.run(&world, Expect::Refused).await;
    let changed = before.changed(&x.snapshot(&world).await);
    let undrained: Vec<&String> = changed
        .iter()
        .filter(|t| !DRAINED.contains(&t.as_str()) && t.as_str() != "jobs")
        .collect();
    assert!(undrained.is_empty(), "fenced: X's {undrained:?} changed");
    for drained in ["audit_log", "webhook_deliveries", "relationship_outbox"] {
        assert!(
            changed.contains(drained),
            "fenced: {drained} was not drained"
        );
    }
    // The dispatcher's deliveries come with their first attempt's job; no other job changed.
    let jobs_after = x.jobs(&world).await;
    let added: Vec<&String> = jobs_after
        .iter()
        .filter(|(id, _)| !jobs_before.contains_key(*id))
        .map(|(_, (kind, _))| kind)
        .collect();
    assert!(!added.is_empty(), "fenced: no delivery job was enqueued");
    assert!(
        added.iter().all(|k| *k == "webhook.deliver"),
        "fenced: {added:?}"
    );
    for (id, row) in &jobs_before {
        assert_eq!(jobs_after.get(id), Some(row), "fenced: job {id} changed");
    }
    assert!(
        x.ipns_record(&world).is_none(),
        "fenced: X's site republished"
    );

    // The control: back home, the same run finds work in X's rows, objects and IPNS record.
    set_residency(world.pool(), x.tenant, "active").await;
    let before = x.snapshot(&world).await;
    assert_eq!(x.old_deliveries(&world).await, 1);
    sweep.run(&world, Expect::Allowed).await;
    let after = x.snapshot(&world).await;
    let changed = before.changed(&after);
    assert_eq!(x.old_deliveries(&world).await, 0, "webhooks.retention");
    assert!(x.ipns_record(&world).is_some(), "sites.ipns_republish");
    for table in [
        "nodes",
        "uploads",
        "events",
        "jobs",
        "dav_locks",
        "s3_multipart_uploads",
        "s3_multipart_orphans",
        "hook_runs",
        "idempotency_keys",
        "confirmation_tokens",
        "blobs",
        "blob_orphan_sightings",
        "rebac_backfill_progress",
        "audit_verify_progress",
        "ipfs_pins",
        "arweave_archives",
        "audit_anchors",
        "tenant_quotas",
        "tenant_usage",
        "ai_insights",
    ] {
        assert!(changed.contains(table), "active: {table} did not change");
    }
    assert_ne!(
        before.objects, after.objects,
        "active: no object was deleted"
    );
}

/// The singletons that list in one transaction and write each item in another, with what the
/// item's write changes once X is `active` again, and how many listing transactions come before
/// the first write (`audit.verify` lists through its progress port, not a transaction).
const LIST_THEN_WRITE: [(&str, &str, usize); 12] = [
    // What a delete in parts left purging, then what has expired.
    ("trash.purge", "nodes", 2),
    // The tenants with a version rule, then X's files.
    ("versions.prune", "versions", 2),
    ("virus_scan.sweep", "nodes", 1),
    ("upload.expiry", "uploads", 1),
    ("s3.multipart_expiry", "s3_multipart_uploads", 1),
    ("arweave.reconcile", "arweave_archives", 1),
    ("rebac.backfill", "rebac_backfill_progress", 1),
    ("audit.anchor_scan", "audit_anchors", 1),
    ("audit.verify", "audit_verify_progress", 0),
    ("quotas.plan_sync", "tenant_quotas", 1),
    ("usage.reconcile", "tenant_usage", 1),
    ("ai.sweep", "ai_insights", 1),
];

#[tokio::test]
async fn a_tenant_fenced_between_a_listing_and_its_write_is_left_alone() {
    let Some(db) = TestDb::migrated().await else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is not set");
        return;
    };
    let world = World::new(&db.db);
    let x = world.seed().await;
    let sweep = Sweep::new(&world);
    world.clock.advance(400 * DAY);
    // A signed checkpoint for the anchor scan.
    sweep.writer.tick().await.unwrap();

    for (name, table, listings) in LIST_THEN_WRITE {
        let task = sweep.singleton(name);
        // The fence lands once the last listing's transaction began.
        world.fence.arm(x.tenant, listings);
        let before = x.snapshot(&world).await;
        tick(task).await;
        assert!(world.fence.fired(), "{name}: the fence never landed");
        let changed = before.changed(&x.snapshot(&world).await);
        assert!(
            changed.is_empty(),
            "{name}: X's {changed:?} changed after the fence"
        );

        // The control: X `active` again, the same tick writes.
        set_residency(world.pool(), x.tenant, "active").await;
        let before = x.snapshot(&world).await;
        tick(task).await;
        let changed = before.changed(&x.snapshot(&world).await);
        assert!(changed.contains(table), "{name}: {table} did not change");
    }
}

#[tokio::test]
async fn the_change_readers_see_a_departed_tenant_and_never_wait_for_a_fence() {
    let Some(db) = TestDb::migrated().await else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is not set");
        return;
    };
    let world = World::new(&db.db);
    let x = world.seed().await;
    // A permission or credential revocation written while X was `active`, read after it moved.
    set_residency(world.pool(), x.tenant, "departed").await;
    let kinds = [EventKind::FileCreated];
    let read = || async {
        let mut tx = world.uow().begin().await.unwrap();
        let up_to = tx.event_reader().safe_watermark().await.unwrap();
        let tenants = tx
            .event_reader()
            .tenants_with_kinds(EventSeq(0), up_to, &kinds)
            .await
            .unwrap();
        tx.rollback().await.unwrap();
        tenants
    };
    assert_eq!(read().await, [x.tenant], "departed");

    // A writer holds X's gate lock and a fence queues behind it: the readers go on.
    set_residency(world.pool(), x.tenant, "active").await;
    let mut writer = world.pool().begin().await.unwrap();
    sqlx::query("SELECT rustdrive_gate_tenant($1, false)")
        .bind(x.tenant.as_uuid())
        .execute(&mut *writer)
        .await
        .unwrap();
    let pool = world.pool().clone();
    let tenant = x.tenant.as_uuid();
    let fence = tokio::spawn(async move {
        let mut conn = pool.acquire().await.unwrap();
        sqlx::query(
            "SELECT pg_advisory_lock(1380188165, rustdrive_tenant_lock_key($1)),
                    pg_advisory_unlock(1380188165, rustdrive_tenant_lock_key($1))",
        )
        .bind(tenant)
        .execute(&mut *conn)
        .await
        .unwrap();
    });
    wait_for_a_waiting_lock(world.pool()).await;
    let tenants = tokio::time::timeout(Duration::from_secs(5), read())
        .await
        .expect("the reader waited for the fence");
    assert_eq!(tenants, [x.tenant], "active, fence pending");
    writer.rollback().await.unwrap();
    fence.await.unwrap();
}

/// Waits until a session waits for an advisory lock.
async fn wait_for_a_waiting_lock(pool: &PgPool) {
    for _ in 0..100 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no session waits for the gate lock");
}

/// Fences a tenant when an armed number of transactions has begun: a fence that lands between
/// a singleton's listing and its write.
#[derive(Debug)]
struct Fence {
    pool: PgPool,
    armed: std::sync::Mutex<Option<(TenantId, usize)>>,
}

impl Fence {
    fn new(pool: PgPool) -> Self {
        Self {
            pool,
            armed: std::sync::Mutex::new(None),
        }
    }

    /// Fences `tenant` when the transaction after the next `after` begins.
    fn arm(&self, tenant: TenantId, after: usize) {
        *self.armed.lock().unwrap() = Some((tenant, after));
    }

    fn fired(&self) -> bool {
        self.armed.lock().unwrap().is_none()
    }

    /// A transaction (or a listing outside one) is about to begin.
    async fn begin(&self) {
        let due = {
            let mut armed = self.armed.lock().unwrap();
            match armed.as_mut() {
                Some((tenant, 0)) => {
                    let tenant = *tenant;
                    *armed = None;
                    Some(tenant)
                }
                Some((_, left)) => {
                    *left -= 1;
                    None
                }
                None => None,
            }
        };
        if let Some(tenant) = due {
            set_residency(&self.pool, tenant, "fenced").await;
        }
    }
}

/// The test's unit of work: Postgres, with the [`Fence`] in front.
#[derive(Debug)]
struct FencingUow {
    inner: Arc<dyn UnitOfWork>,
    fence: Arc<Fence>,
}

#[async_trait]
impl UnitOfWork for FencingUow {
    async fn begin(&self) -> Result<Box<dyn Tx>, AppError> {
        self.fence.begin().await;
        self.inner.begin().await
    }
}

/// `audit.verify`'s progress, with the [`Fence`] after its listing.
#[derive(Debug)]
struct FencingProgress {
    inner: PgAuditVerifyProgress,
    fence: Arc<Fence>,
}

#[async_trait]
impl AuditVerifyProgress for FencingProgress {
    async fn all(&self) -> Result<Vec<VerifyProgress>, AppError> {
        let all = self.inner.all().await;
        self.fence.begin().await;
        all
    }

    async fn save(&self, progress: &VerifyProgress) -> Result<(), AppError> {
        self.inner.save(progress).await
    }
}

/// Whether the tasks may act on X.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expect {
    /// X is not `active`: every task must succeed without touching it.
    Refused,
    /// X is `active`: every task succeeds and acts on its rows, and every kind is claimed.
    Allowed,
}

/// The services over the test database, with in-memory blobs, KMS and publishing ports.
struct World {
    services: Services,
    clock: Arc<FakeClock>,
    store: Arc<FakeBlobStore>,
    ipfs: Arc<FakeIpfs>,
    fence: Arc<Fence>,
    db: Database,
}

impl World {
    fn new(db: &Database) -> Self {
        let clock = Arc::new(FakeClock::default());
        clock.set(OffsetDateTime::now_utc());
        let store = Arc::new(FakeBlobStore::default());
        let kms = Arc::new(FakeKms);
        let fence = Arc::new(Fence::new(db.pool().clone()));
        let uow: Arc<dyn UnitOfWork> = Arc::new(FencingUow {
            inner: Arc::new(PgUnitOfWork::new(db)),
            fence: fence.clone(),
        });
        let services = Services {
            uow: uow.clone(),
            authz: Arc::new(PgAuthz::new(db)),
            blobs: store.clone(),
            keys: ContentKeys::new(kms.clone()),
            kms,
            audit: Arc::new(PgAuditLog::new(db)),
            hooks: Arc::new(FakeHooks::default()),
            clock: clock.clone(),
            ids: Arc::new(UuidV7Ids),
            relationships: Relationships::without_graph(uow),
            rate_limiter: Arc::new(PgRateLimiter::new(db)),
            routes: rustdrive_application::tenancy::RoutingKeys::local(),
            search: Arc::new(PgSearchIndex::new(db)),
            schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
            settings: Settings::default(),
        };
        Self {
            services,
            clock,
            store,
            ipfs: Arc::new(FakeIpfs::default()),
            fence,
            db: db.clone(),
        }
    }

    fn pool(&self) -> &PgPool {
        self.db.pool()
    }

    fn uow(&self) -> Arc<dyn UnitOfWork> {
        self.services.uow.clone()
    }

    /// Provisions tenant X with its personal drive and every kind of row (module docs).
    async fn seed(&self) -> Seeded {
        let provisioner = Provisioner::new(&self.services, KmsKeyId("test-master".into()));
        let caller = Caller {
            org: OrgId::new("org-x"),
            subject: SubjectId::new("alice"),
            roles: admin(),
        };
        let tenant = provisioner.resolve(&caller).await.unwrap();
        let ctx = alice(tenant);
        dispatch_from_the_start(self.pool()).await;
        let mut x = Seeded {
            ipns: None,
            tenant,
            short_id: scalar(
                self.pool(),
                "SELECT short_id FROM tenants WHERE id = $1",
                tenant,
            )
            .await,
            root: NodeId::from_uuid(
                scalar(
                    self.pool(),
                    "SELECT root_id FROM drives WHERE tenant_id = $1",
                    tenant,
                )
                .await,
            ),
        };
        x.seed_tree(self, &ctx).await;
        x.seed_rows(self).await;
        x.seed_objects(self).await;
        x.ipns = Some(x.seed_ipns_key(self).await);
        x
    }
}

fn admin() -> BTreeSet<Role> {
    BTreeSet::from([Role::Admin])
}

/// Alice, X's admin.
fn alice(tenant: TenantId) -> RequestContext {
    RequestContext {
        install_permissions: std::collections::BTreeSet::new(),
        tenant,
        subject: SubjectId::new("alice"),
        permissions: permissions_for(&admin()),
        roles: admin(),
        scopes: Scope::ALL.into_iter().collect(),
        request_id: None,
    }
}

/// Tenant X and what the seed needs to refer to.
struct Seeded {
    tenant: TenantId,
    short_id: String,
    root: NodeId,
    /// X's site's IPNS name.
    ipns: Option<IpnsName>,
}

/// The key the IPFS node holds for X's site (so its republish needs no KMS-sealed key).
const SITE_KEY: &[u8] = b"x-site-ipns-key";

impl Seeded {
    /// Through the use cases: folders, files, trash, an unfinished upload, a quarantined file.
    async fn seed_tree(&self, w: &World, ctx: &RequestContext) {
        let s = &w.services;
        let folder = |name: &str| CreateFolder {
            parent: self.root,
            name: name.to_owned(),
        };
        let old = create_folder(s, ctx, folder("old")).await.unwrap();
        trash_node(s, ctx, old.id).await.unwrap();
        create_folder(s, ctx, folder("site")).await.unwrap();
        for name in ["kept.txt", "infected.txt", "versioned.txt"] {
            upload(s, ctx, self.root, name).await;
        }
        let sql = "SELECT id FROM nodes WHERE tenant_id = $1 AND name = 'versioned.txt'";
        let versioned = NodeId::from_uuid(scalar(w.pool(), sql, self.tenant).await);
        let second = target_from(None, None, Some(versioned)).unwrap();
        upload_to(s, ctx, second, "a second version").await;
        let target = target_from(Some(self.root), Some("big.bin".to_owned()), None).unwrap();
        let cmd = CreateUpload {
            target,
            length: 10,
            mime_type: "application/octet-stream".into(),
        };
        create_upload(s, ctx, cmd).await.unwrap();
        let quarantine =
            "UPDATE nodes SET quarantined = true WHERE tenant_id = $1 AND name = 'infected.txt'";
        exec(w.pool(), quarantine, self.tenant).await;
    }

    /// Rows no use case writes without an external system, inserted directly.
    async fn seed_rows(&self, w: &World) {
        for sql in SEED_ROWS {
            let sql = sql.replace("{short}", &self.short_id);
            exec(w.pool(), &sql, self.tenant).await;
        }
        let kinds = SWEPT.lines().filter_map(|l| l.strip_prefix("kind "));
        for kind in kinds {
            exec(
                w.pool(),
                &format!(
                    "INSERT INTO jobs (tenant_id, id, kind, payload, max_attempts, run_at)
                     VALUES ($1, gen_random_uuid(), '{kind}', '{{}}', 3, now())"
                ),
                self.tenant,
            )
            .await;
        }
    }

    /// The objects of the seeded blobs and staged parts, and an orphan nothing names.
    async fn seed_objects(&self, w: &World) {
        let short = &self.short_id;
        for key in [
            format!("t/{short}/gc-candidate"),
            format!("t/{short}/collecting"),
            format!("t/{short}/orphan"),
            format!("staging/{short}/part-1"),
            format!("staging/{short}/orphan-part"),
        ] {
            let body = Bytes::from_static(b"ciphertext");
            let len = body.len() as u64;
            w.store
                .put(&key, Box::pin(futures::stream::iter([Ok(body)])), len)
                .await
                .unwrap();
        }
    }

    /// Creates and deletes a folder: an audited `file.deleted` event.
    async fn delete_a_folder(&self, w: &World) {
        let (s, ctx) = (&w.services, &alice(self.tenant));
        let cmd = CreateFolder {
            parent: self.root,
            name: "late".to_owned(),
        };
        let late = create_folder(s, ctx, cmd).await.unwrap();
        delete_node(s, ctx, late.id).await.unwrap();
    }

    /// X's site's key in the IPFS node's keystore; returns its IPNS name.
    async fn seed_ipns_key(&self, w: &World) -> IpnsName {
        let sql = "SELECT id FROM sites WHERE tenant_id = $1";
        let site: Uuid = scalar(w.pool(), sql, self.tenant).await;
        let key = KeyMaterial::new(SITE_KEY.to_vec());
        let name = key_name(SiteId::from_uuid(site));
        w.ipfs.import_key(&name, &key).await.unwrap()
    }

    /// The IPNS record of X's site, once republished.
    fn ipns_record(&self, w: &World) -> Option<String> {
        let name = self.ipns.as_ref().unwrap();
        w.ipfs.resolve(name).map(|(cid, _)| cid.to_string())
    }

    /// X's webhook deliveries past every retention.
    async fn old_deliveries(&self, w: &World) -> i64 {
        let sql = "SELECT count(*) FROM webhook_deliveries
                   WHERE tenant_id = $1 AND created_at < now() - interval '300 days'";
        scalar(w.pool(), sql, self.tenant).await
    }

    /// A checksum of X's rows in every table that has a `tenant_id` (its residency row aside),
    /// and the blob store's keys.
    async fn snapshot(&self, w: &World) -> Snapshot {
        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT c.table_name::text FROM information_schema.columns c
             JOIN information_schema.tables t USING (table_schema, table_name)
             WHERE c.table_schema = 'public' AND c.column_name = 'tenant_id'
               AND t.table_type = 'BASE TABLE' AND c.table_name <> 'tenant_residency'
             ORDER BY 1",
        )
        .fetch_all(w.pool())
        .await
        .unwrap();
        let mut rows = BTreeMap::new();
        for table in tables {
            // `table` comes from the catalog, not from input.
            let sql = format!(
                "SELECT md5(coalesce(string_agg(t::text, E'\\n' ORDER BY t::text), ''))
                 FROM \"{table}\" t WHERE tenant_id = $1"
            );
            let sum: String = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(self.tenant.as_uuid())
                .fetch_one(w.pool())
                .await
                .unwrap();
            rows.insert(table, sum);
        }
        let sql = "SELECT md5(t::text) FROM tenants t WHERE id = $1";
        let tenant: String = scalar(w.pool(), sql, self.tenant).await;
        rows.insert("tenants".into(), tenant);
        Snapshot {
            rows,
            objects: w.store.keys(),
        }
    }

    /// X's jobs: kind and row text by ID.
    async fn jobs(&self, w: &World) -> BTreeMap<Uuid, (String, String)> {
        let rows: Vec<(Uuid, String, String)> =
            sqlx::query_as("SELECT id, kind, j::text FROM jobs j WHERE tenant_id = $1")
                .bind(self.tenant.as_uuid())
                .fetch_all(w.pool())
                .await
                .unwrap();
        rows.into_iter()
            .map(|(id, kind, row)| (id, (kind, row)))
            .collect()
    }
}

/// Rows of X (`$1`) that the singletons act on. `{short}` is X's short ID. Timestamps are the
/// database's; the test's clock runs 400 days ahead of them.
const SEED_ROWS: &[&str] = &[
    // A zero-refcount blob past the grace period and one being collected.
    "INSERT INTO blobs (tenant_id, id, object_key, size, refcount, wrapped_dek, kek_version,
                        cipher, segment_size, confidential, state, gc_candidate_at)
     VALUES ($1, gen_random_uuid(), 't/{short}/gc-candidate', 10, 0, '\\x01', 1,
             'xchacha20poly1305', 65536, true, 'active', now() - interval '30 days'),
            ($1, gen_random_uuid(), 't/{short}/collecting', 10, 0, '\\x01', 1,
             'xchacha20poly1305', 65536, true, 'collecting', now() - interval '30 days')",
    // `versioned.txt` keeps its newest version only.
    "INSERT INTO retention_policies (tenant_id, id, revision, version_keep_last, effective_at,
                                     created_by)
     VALUES ($1, gen_random_uuid(), 1, 1, now(), 'alice')",
    "INSERT INTO dav_locks (tenant_id, token, node_id, owner_id, scope, depth, expires_at)
     SELECT $1, 'urn:uuid:' || gen_random_uuid(), id, 'alice', 'exclusive', '0',
            now() - interval '1 day'
     FROM nodes WHERE tenant_id = $1 AND name = 'kept.txt'",
    "INSERT INTO s3_multipart_uploads (tenant_id, id, root_id, object_key, dek_wrapped,
                                       kek_version, metadata, created_by, expires_at)
     SELECT $1, '00000000-0000-4000-8000-000000000001', root_id, 'big.bin', '\\x01', 1, '{}',
            'alice', now() - interval '1 day'
     FROM drives WHERE tenant_id = $1",
    "INSERT INTO s3_multipart_parts (tenant_id, upload_id, part_number, size, etag, staging_key)
     VALUES ($1, '00000000-0000-4000-8000-000000000001', 1, 10, 'etag',
             'staging/{short}/part-1')",
    "INSERT INTO s3_multipart_orphans (tenant_id, staging_key)
     VALUES ($1, 'staging/{short}/orphan-part')",
    "INSERT INTO webhook_subscriptions (tenant_id, id, owner_id, target_url, filter,
                                        secret_sealed, kek_version, start_seq)
     VALUES ($1, gen_random_uuid(), 'alice', 'https://hooks.example.com/x', '{}', '\\x01', 1, 0)",
    "INSERT INTO webhook_deliveries (tenant_id, id, subscription_id, event_seq, event_kind,
                                     generation, webhook_id, created_at)
     SELECT $1, gen_random_uuid(), id, 0, 'file.created', 0, 'msg_' || repeat('a', 64),
            now() - interval '400 days'
     FROM webhook_subscriptions WHERE tenant_id = $1",
    "INSERT INTO hook_components (tenant_id, id, name, version, sha256, wit_version, size, wasm,
                                  created_by)
     VALUES ($1, gen_random_uuid(), 'scan', 1, repeat('0', 64), '0.1.0', 1, '\\x00', 'alice')",
    "INSERT INTO hook_runs (tenant_id, id, component_id, trigger, outcome, created_at)
     SELECT $1, gen_random_uuid(), id, 'post_commit', 'completed', now() - interval '400 days'
     FROM hook_components WHERE tenant_id = $1",
    "INSERT INTO idempotency_keys (tenant_id, actor_id, key, request_hash, status, content_type,
                                   body, expires_at)
     VALUES ($1, 'alice', 'k1', '\\x01', 201, 'application/json', '\\x7b7d',
             now() - interval '1 day')",
    "INSERT INTO confirmation_tokens (tenant_id, token_hash, actor, action, target, params_hash,
                                      expires_at)
     VALUES ($1, sha256('x'::bytea), 'alice', 'site.publish', gen_random_uuid(),
             sha256('p'::bytea), now() - interval '2 days')",
    // Pins and archives of a version that no longer exists.
    "INSERT INTO ipfs_pins (tenant_id, id, node_id, version_id, blob_id, cid, state,
                            requested_by)
     SELECT $1, gen_random_uuid(), id, gen_random_uuid(), gen_random_uuid(),
            'bafkreigh2akiscaildc', 'pinned', 'alice'
     FROM nodes WHERE tenant_id = $1 AND name = 'kept.txt'",
    "INSERT INTO arweave_archives (tenant_id, id, node_id, version_id, blob_id, mode, state,
                                   cost, requested_by, updated_at)
     SELECT $1, gen_random_uuid(), id, gen_random_uuid(), gen_random_uuid(), 'full', 'pending',
            0, 'alice', now() - interval '1 day'
     FROM nodes WHERE tenant_id = $1 AND name = 'kept.txt'",
    "INSERT INTO sites (tenant_id, id, folder_id, slug, target, state, ipns_name, published_by,
                        ipfs_root_cid)
     SELECT $1, gen_random_uuid(), id, 'x-site', 'ipfs', 'published', 'k51qzi5uqu5dl',
            'alice', 'bafybeigdyrzt5sfp7udm7hu76uh7y26nf3efuylqabf3oclgtqy55fbzdi'
     FROM nodes WHERE tenant_id = $1 AND name = 'site'",
    "INSERT INTO audit_anchoring (tenant_id, enabled, interval_minutes) VALUES ($1, true, 15)",
    // What is known about `kept.txt`, whose organization withdrew its consent.
    "INSERT INTO tenant_ai (tenant_id, provider_id, notice_sha256, consented_by, consented_at,
                            withdrawn_by, withdrawn_at)
     VALUES ($1, 'gateway', sha256('n'::bytea), 'alice', now(), 'alice', now())",
    "INSERT INTO ai_insights (tenant_id, source_blob_id, state, reason, pipeline_version,
                              provider_id, retry_at)
     SELECT $1, v.blob_id, 'failed', 'error', 1, 'gateway', now()
     FROM nodes n JOIN versions v ON v.tenant_id = n.tenant_id AND v.id = n.current_version_id
     WHERE n.tenant_id = $1 AND n.name = 'kept.txt'",
    // A delivered outbox entry past the prune's retention; the seed's own entries are pending
    // and old enough for the relay.
    "INSERT INTO relationship_outbox (tenant_id, payload, objects, state, delivered_at,
                                      created_at)
     SELECT tenant_id, payload, objects, 'delivered', now(), now() - interval '400 days'
     FROM relationship_outbox WHERE tenant_id = $1 LIMIT 1",
    "UPDATE relationship_outbox SET created_at = now() - interval '1 hour'
     WHERE tenant_id = $1 AND state = 'pending'",
    // A dead job, and a running one whose lease expired on its last attempt.
    "INSERT INTO jobs (tenant_id, id, kind, payload, state, attempts, max_attempts, run_at,
                       last_error)
     VALUES ($1, gen_random_uuid(), 'keys.rotate', '{}', 'dead', 1, 1, now(), 'seeded')",
    "INSERT INTO jobs (tenant_id, id, kind, payload, state, attempts, max_attempts, run_at,
                       locked_by, locked_until, last_error)
     VALUES ($1, gen_random_uuid(), 'virus_scan', '{}', 'running', 3, 3, now(), 'gone',
             now() - interval '1 hour', 'seeded')",
];

/// Every registered singleton, the job kinds, the audit writer and the idempotency purge.
struct Sweep {
    registry: JobRegistry,
    writer: AuditWriter,
}

impl Sweep {
    fn new(w: &World) -> Self {
        let mut registry = JobRegistry::new();
        for task in singletons(w) {
            registry.register_singleton(task).unwrap();
        }
        let kinds = SWEPT.lines().filter_map(|l| l.strip_prefix("kind "));
        for kind in kinds {
            registry
                .register(Arc::new(RecordingHandler::new(kind)), 1)
                .unwrap();
        }
        let writer = AuditWriter::new(
            w.services.audit.clone(),
            Arc::new(FakeSingletonLock::default()),
            w.services.kms.clone(),
            w.clock.clone(),
            WriterSettings {
                batch: 100,
                checkpoints: CheckpointPolicy::default(),
                signing_key: KmsKeyId(DEFAULT_SIGNING_KEY.into()),
            },
        );
        Self { registry, writer }
    }

    /// The sweep runs exactly the worker's singletons.
    fn assert_covers_the_worker(&self) {
        let listed: BTreeSet<&str> = SWEPT
            .lines()
            .filter_map(|l| l.strip_prefix("singleton "))
            .collect();
        let swept: BTreeSet<&str> = self
            .registry
            .singletons()
            .iter()
            .map(|t| t.name())
            .collect();
        assert_eq!(swept, listed, "the sweep's singletons are the worker's");
    }

    async fn run(&self, w: &World, expect: Expect) {
        for task in self.registry.singletons() {
            tick(task).await;
        }
        for limit in self.registry.limits() {
            let claimed = claim(w, limit.clone()).await;
            match expect {
                Expect::Refused => assert!(claimed.is_none(), "{} claimed {claimed:?}", limit.kind),
                Expect::Allowed => assert!(claimed.is_some(), "{} not claimed", limit.kind),
            }
        }
        self.writer.tick().await.unwrap();
        let mut tx = w.uow().begin().await.unwrap();
        let purged = tx.idempotency().purge_expired(w.clock.now(), 100).await;
        tx.commit().await.unwrap();
        let expected = match expect {
            Expect::Refused => 0,
            Expect::Allowed => 1,
        };
        assert_eq!(purged.unwrap(), expected, "idempotency keys purged");
    }

    fn singleton(&self, name: &str) -> &Arc<dyn SingletonTask> {
        let found = self.registry.singletons().iter().find(|t| t.name() == name);
        found.unwrap_or_else(|| panic!("no singleton {name}"))
    }
}

/// One tick of `task`, which must succeed.
async fn tick(task: &Arc<dyn SingletonTask>) {
    let lock = Arc::new(FakeSingletonLock::default());
    let mut runner = SingletonRunner::new(lock, task.clone());
    let ran = runner.step().await;
    ran.unwrap_or_else(|e| panic!("{}: {e:?}", task.name()));
    runner.release().await.unwrap();
}

/// One claim of `limit`'s kind, committed.
async fn claim(w: &World, limit: KindLimit) -> Option<Uuid> {
    let now = w.clock.now();
    let kinds = [limit];
    let claim = Claim {
        worker: "sweep",
        kinds: &kinds,
        now,
        lease_until: now + Duration::from_mins(1),
    };
    let mut tx = w.uow().begin().await.unwrap();
    let job = tx.jobs().claim(&claim).await.unwrap();
    tx.commit().await.unwrap();
    job.map(|j| j.id.as_uuid())
}

/// The worker's singletons (`wiring::jobs::register`), over the test database and fakes.
fn singletons(w: &World) -> Vec<Arc<dyn SingletonTask>> {
    let s = &w.services;
    let uow = w.uow();
    let clock: Arc<dyn Clock> = w.clock.clone();
    let blobs: Arc<dyn BlobStore> = w.store.clone();
    let settings = &s.settings;
    let gc = GcDeps {
        uow: uow.clone(),
        store: blobs.clone(),
        clock: clock.clone(),
        holds: Arc::new(PgBlobHolds),
        settings: GcSettings {
            mode: GcMode::Enforce,
            grace: Duration::from_hours(1),
            batch: NonZeroU16::new(100).unwrap(),
        },
    };
    let verify = PeriodicVerify::new(PeriodicVerifyPorts {
        audit: s.audit.clone(),
        kms: s.kms.clone(),
        uow: uow.clone(),
        progress: Arc::new(FencingProgress {
            inner: PgAuditVerifyProgress::new(&w.db),
            fence: w.fence.clone(),
        }),
        failures: Arc::new(NoFailures),
        clock: clock.clone(),
        policy: VerifyPolicy::default(),
    });
    let graph = Arc::new(FakeRebac::default());
    let timing = DeliveryTiming::from_write_timeout(SECOND);
    let mut tasks: Vec<Arc<dyn SingletonTask>> = vec![
        Arc::new(TrashPurge::new(
            uow.clone(),
            clock.clone(),
            settings.trash_retention,
        )),
        Arc::new(VersionPrune::new(uow.clone(), clock.clone(), DAY)),
        Arc::new(UploadExpiry::new(uow.clone(), blobs.clone(), clock.clone())),
        Arc::new(EventPurge::new(
            uow.clone(),
            clock.clone(),
            settings.event_retention,
        )),
        Arc::new(QuarantineSweep::new(uow.clone(), clock.clone(), DAY)),
        Arc::new(MultipartExpiry::new(
            uow.clone(),
            blobs.clone(),
            clock.clone(),
        )),
        Arc::new(LockSweep::new(uow.clone(), clock.clone())),
        Arc::new(RebacBackfill::new(uow.clone())),
        Arc::new(OutboxPrune::new(uow.clone())),
        Arc::new(OutboxRelay::new(graph, uow.clone(), timing)),
        Arc::new(Dispatcher::new(
            uow.clone(),
            clock.clone(),
            s.ids.clone(),
            SECOND,
        )),
        Arc::new(DeliveryRetention::new(
            uow.clone(),
            clock.clone(),
            settings.event_retention,
        )),
        Arc::new(RunRetention::new(
            uow.clone(),
            clock.clone(),
            settings.hooks.run_retention,
        )),
        Arc::new(AiSweep::new(
            uow.clone(),
            clock.clone(),
            s.ids.clone(),
            settings.ai.clone(),
        )),
        Arc::new(ConfirmationPurge::new(uow, clock)),
        Arc::new(BlobGc::new(gc.clone())),
        Arc::new(BlobReconcile::new(gc)),
        Arc::new(verify),
    ];
    tasks.extend(publishing_singletons(w));
    tasks.extend(quota_singletons(w));
    tasks
}

/// The quotas singletons, with the operator plan source.
fn quota_singletons(w: &World) -> [Arc<dyn SingletonTask>; 2] {
    let quotas = w.services.settings.quotas.clone();
    let sync = PlanSync::new(
        w.uow(),
        Arc::new(OperatorPlans::new(w.uow())),
        w.clock.clone(),
        quotas.clone(),
        SyncSettings::default(),
    );
    let reconcile = UsageReconcile::new(
        w.uow(),
        Arc::new(PgUsageReconcileReader::new(&w.db)),
        w.clock.clone(),
        quotas.levels,
        ReconcileSettings::default(),
    );
    [Arc::new(sync), Arc::new(reconcile)]
}

/// The phase-6 singletons, with IPFS and Arweave on (in-memory fakes).
fn publishing_singletons(w: &World) -> [Arc<dyn SingletonTask>; 4] {
    let s = &w.services;
    let publishing = Publishing {
        ipfs: Some(w.ipfs.clone()),
        arweave: Some(Arc::new(FakeArweave::default())),
        ..Publishing::default()
    };
    let arweave = publishing.arweave.clone().unwrap();
    let ipfs = IpfsJobPorts {
        uow: w.uow(),
        blobs: w.store.clone(),
        keys: s.keys.clone(),
        clock: w.clock.clone(),
        ids: s.ids.clone(),
        publishing: publishing.clone(),
    };
    let sites = SiteJobPorts {
        uow: w.uow(),
        blobs: w.store.clone(),
        keys: s.keys.clone(),
        kms: s.kms.clone(),
        clock: w.clock.clone(),
        ids: s.ids.clone(),
        publishing: publishing.clone(),
        settings: SiteBuildSettings::default(),
    };
    let anchors = AnchorPorts {
        uow: w.uow(),
        audit: s.audit.clone(),
        arweave: Some(arweave.clone()),
        clock: w.clock.clone(),
        ids: s.ids.clone(),
        settings: AnchorSettings::default(),
    };
    let archives = ArchiveJobPorts::new(s, arweave, publishing.arweave_settings);
    [
        Arc::new(OrphanSweep::new(ipfs)),
        Arc::new(ArchiveReconcile::new(archives)),
        Arc::new(IpnsRepublish::new(Arc::new(sites))),
        Arc::new(AnchorScan::new(anchors)),
    ]
}

/// The verification's verdicts are not what the sweep checks: its progress rows are.
#[derive(Debug)]
struct NoFailures;

impl VerifyFailures for NoFailures {
    fn failed(&self, _: TenantId, _: &Broken) {}

    fn unverified(&self, _: TenantId, _: &AppError) {}
}

/// X's rows and the blob store's keys at one point.
#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    rows: BTreeMap<String, String>,
    objects: Vec<String>,
}

impl Snapshot {
    /// The tables whose X rows differ, and `blob store` if an object came or went.
    fn changed(&self, after: &Snapshot) -> BTreeSet<String> {
        let mut changed: BTreeSet<String> = self
            .rows
            .iter()
            .filter(|(table, sum)| after.rows.get(*table) != Some(sum))
            .map(|(table, _)| table.clone())
            .collect();
        if self.objects != after.objects {
            changed.insert("blob store".into());
        }
        changed
    }
}

async fn upload(s: &Services, ctx: &RequestContext, parent: NodeId, name: &str) {
    let target = target_from(Some(parent), Some(name.to_owned()), None).unwrap();
    upload_to(s, ctx, target, &format!("content of {name}")).await;
}

async fn upload_to(s: &Services, ctx: &RequestContext, target: UploadTarget, content: &str) {
    let body = Bytes::from(content.to_owned());
    let cmd = SimpleUpload {
        target,
        mime_type: "text/plain".into(),
        body: Box::pin(futures::stream::iter([Ok(body)])),
    };
    simple_upload(s, ctx, cmd).await.unwrap();
}

/// Has the webhook dispatcher read every event from the start, not from its first run.
async fn dispatch_from_the_start(pool: &PgPool) {
    sqlx::query("UPDATE webhook_dispatch_state SET after_seq = 0")
        .execute(pool)
        .await
        .unwrap();
}

async fn set_residency(pool: &PgPool, tenant: TenantId, state: &str) {
    sqlx::query("UPDATE tenant_residency SET state = $2, changed_at = now() WHERE tenant_id = $1")
        .bind(tenant.as_uuid())
        .bind(state)
        .execute(pool)
        .await
        .unwrap();
}

/// Runs `sql`, whose only parameter (if any) is `$1`, the tenant.
async fn exec(pool: &PgPool, sql: &str, tenant: TenantId) {
    let query = sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()));
    let query = if sql.contains("$1") {
        query.bind(tenant.as_uuid())
    } else {
        query
    };
    query
        .execute(pool)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

async fn scalar<T>(pool: &PgPool, sql: &'static str, tenant: TenantId) -> T
where
    T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
{
    sqlx::query_scalar(sql)
        .bind(tenant.as_uuid())
        .fetch_one(pool)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
}

/// A fresh migrated database, dropped when the test ends (pass or fail).
struct TestDb {
    db: Database,
    admin_url: String,
    name: String,
}

impl TestDb {
    async fn migrated() -> Option<Self> {
        // The tests of this file run in parallel: the counter tells their databases apart.
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
        let name = format!(
            "rd_test_residency_{}_{}_{}",
            OffsetDateTime::now_utc().unix_timestamp_nanos(),
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        );
        let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
        // `name` is a fixed prefix plus digits and underscores, so interpolating it is safe.
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&mut admin)
            .await
            .unwrap();
        let (base, _) = admin_url.rsplit_once('/').unwrap();
        let db = Database::connect_lazy(&DbSettings {
            url: format!("{base}/{name}"),
            max_connections: 8,
        })
        .unwrap();
        db.migrate().await.unwrap();
        Some(Self {
            db,
            admin_url,
            name,
        })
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
