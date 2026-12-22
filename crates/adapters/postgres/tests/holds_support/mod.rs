//! Shared by the legal-hold tests over PostgreSQL (`deletion_paths.rs`, `hold_races.rs`): the use
//! cases over one fresh shard, with fakes for everything outside the database, and a held folder
//! with content to look after. Needs `moves_support` and
//! `usage_support` in the same test binary.
#![allow(dead_code, reason = "each test binary uses a part of this module")]

pub mod insights;

use std::collections::BTreeSet;
use std::sync::Arc;

use bytes::Bytes;
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::content::ContentKeys;
use rustdrive_application::fakes::FakeThumbnailRenderer;
use rustdrive_application::fakes::thumbnail_renderer::FAKE_JPEG;
use rustdrive_application::fakes::{
    FakeAuditLog, FakeBlobStore, FakeClock, FakeHooks, FakeKms, FakeRateLimiter, FakeRebac,
};
use rustdrive_application::jobs::{Backoff, Finished, JobRegistry, JobRunner, WorkerSettings};
use rustdrive_application::metadata_schemas::JsonSchemaValidator;
use rustdrive_application::outbox::Relationships;
use rustdrive_application::outbox::delivery::DeliveryTiming;
use rustdrive_application::ports::blob_store::ByteStream;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::{RenderedThumbnail, Rendering, ThumbnailRenderer};
use rustdrive_application::tenancy::RoutingKeys;
use rustdrive_application::usecases::drives;
use rustdrive_application::usecases::keys::testing::read_blob;
use rustdrive_application::usecases::legal_holds::{
    HoldChange, HoldOn, LiftHold, PlaceHold, lift_hold, place_hold,
};
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::thumbnails::{ThumbnailJob, thumbnail_job};
use rustdrive_application::usecases::tree::{self, CreateFolder, UpdateNode};
use rustdrive_application::usecases::upload::{SimpleUpload, simple_upload, target_from};
use rustdrive_application::{AppError, RequestContext, Services, Settings};
use rustdrive_domain::{
    BlobId, DriveId, HoldId, JobId, Node, NodeId, OrgId, Permission, Role, Scope, SubjectId,
    TenantId, ThumbnailSize,
};
use rustdrive_postgres::{PgAuthz, PgSearchIndex, PgUnitOfWork};
use uuid::Uuid;

use crate::moves_support::{TestDb, shard_db};

/// The held folder's file: what its versions say, oldest first.
pub const VERSIONS: [&[u8]; 2] = [b"held, the first version", b"held, the second version"];

/// One shard with organization `acme`, alice's personal drive and counsel, who may place holds.
/// Counsel is no administrator of keys or drives.
pub struct Stack {
    pub services: Services,
    pub clock: Arc<FakeClock>,
    pub store: Arc<FakeBlobStore>,
    pub graph: Arc<FakeRebac>,
    pub alice: RequestContext,
    pub counsel: RequestContext,
    pub drive: DriveId,
    pub root: NodeId,
    /// Last, so the database is dropped after everything that holds its pool.
    pub db: TestDb,
}

/// A folder under a hold, with `held.txt` in two versions.
pub struct Held {
    pub hold: HoldId,
    pub folder: NodeId,
    pub file: NodeId,
}

/// `None` without a database.
pub async fn stack() -> Option<Stack> {
    Some(stack_on(shard_db().await?).await)
}

/// The stack over a migrated shard.
pub async fn stack_on(db: TestDb) -> Stack {
    let kms = Arc::new(FakeKms);
    // A hold is lifted at the database's time, so the other clock starts there.
    let clock = Arc::new(FakeClock::default());
    clock.set(time::OffsetDateTime::now_utc());
    let store = Arc::new(FakeBlobStore::default());
    let graph = Arc::new(FakeRebac::default());
    let uow = Arc::new(PgUnitOfWork::new(&db));
    let mut settings = Settings::default();
    // Nothing is sent before the organization consents (`Stack::consent`).
    rustdrive_application::usecases::ai::testing::turn_on(&mut settings);
    let services = Services {
        uow: uow.clone(),
        authz: Arc::new(PgAuthz::new(&db)),
        blobs: store.clone(),
        keys: ContentKeys::new(kms.clone()),
        kms,
        audit: Arc::new(FakeAuditLog::default()),
        hooks: Arc::new(FakeHooks::default()),
        clock: clock.clone(),
        ids: Arc::new(UuidV7Ids),
        relationships: Relationships::new(graph.clone(), uow, DeliveryTiming::default()),
        rate_limiter: Arc::new(FakeRateLimiter::new(clock.clone())),
        search: Arc::new(PgSearchIndex::new(&db)),
        schemas: Arc::new(JsonSchemaValidator::new()),
        routes: RoutingKeys::local(),
        settings,
    };
    let alice = sign_in(&services, "alice").await;
    let mut counsel = sign_in(&services, "counsel").await;
    counsel.scopes.insert(Scope::Admin);
    counsel.permissions.insert(Permission::AdminLegalHold);
    let drives = drives::list_drives(&services, &alice).await.unwrap();
    let drive = &drives[0].drive;
    Stack {
        drive: drive.id,
        root: drive.root,
        services,
        clock,
        store,
        graph,
        alice,
        counsel,
        db,
    }
}

async fn sign_in(s: &Services, who: &str) -> RequestContext {
    let roles = BTreeSet::from([Role::Member]);
    let caller = Caller {
        org: OrgId::new("acme"),
        subject: SubjectId::new(who),
        roles: roles.clone(),
    };
    let provisioner = Provisioner::new(s, KmsKeyId("test-master".into()));
    RequestContext {
        install_permissions: BTreeSet::new(),
        tenant: provisioner.resolve(&caller).await.unwrap(),
        subject: SubjectId::new(who),
        permissions: permissions_for(&roles),
        roles,
        scopes: BTreeSet::from([Scope::Read, Scope::Write]),
        request_id: None,
    }
}

impl Stack {
    pub fn tenant(&self) -> TenantId {
        self.alice.tenant
    }

    pub async fn folder(&self, parent: NodeId, name: &str) -> NodeId {
        let cmd = CreateFolder {
            parent,
            name: name.into(),
        };
        let folder = tree::create_folder(&self.services, &self.alice, cmd).await;
        folder.unwrap().id
    }

    /// Alice uploads `data` as `name` in `parent`, or as a new version of the file there.
    pub async fn upload(
        &self,
        parent: NodeId,
        name: &str,
        data: &'static [u8],
    ) -> Result<Node, AppError> {
        let cmd = SimpleUpload {
            target: target_from(Some(parent), Some(name.into()), None).unwrap(),
            mime_type: "text/plain".into(),
            body: Box::pin(futures::stream::iter([Ok(Bytes::from_static(data))])),
        };
        let uploaded = simple_upload(&self.services, &self.alice, cmd).await?;
        Ok(uploaded.node)
    }

    pub async fn new_version(&self, file: NodeId, data: &'static [u8]) {
        let cmd = SimpleUpload {
            target: target_from(None, None, Some(file)).unwrap(),
            mime_type: "text/plain".into(),
            body: Box::pin(futures::stream::iter([Ok(Bytes::from_static(data))])),
        };
        simple_upload(&self.services, &self.alice, cmd)
            .await
            .unwrap();
    }

    pub async fn rename(&self, node: NodeId, name: &str) {
        let cmd = UpdateNode {
            name: Some(name.into()),
            ..UpdateNode::new(node)
        };
        tree::update_node(&self.services, &self.alice, cmd, |_| Ok(()))
            .await
            .unwrap();
    }

    pub async fn hold(&self, on: NodeId) -> HoldChange {
        self.hold_on(HoldOn::Node(on)).await
    }

    pub async fn hold_user(&self, who: &str) -> HoldChange {
        self.hold_on(HoldOn::User(SubjectId::new(who))).await
    }

    async fn hold_on(&self, on: HoldOn) -> HoldChange {
        let cmd = PlaceHold {
            name: "Case 7".into(),
            reason: "litigation".into(),
            targets: vec![on],
        };
        place_hold(&self.services, &self.counsel, cmd)
            .await
            .unwrap()
    }

    pub async fn lift(&self, id: HoldId) {
        let cmd = LiftHold {
            id,
            reason: "settled".into(),
            confirm_name: "Case 7".into(),
        };
        lift_hold(&self.services, &self.counsel, cmd).await.unwrap();
    }

    /// A folder with a file of two versions, then a hold on the folder.
    pub async fn held_folder(&self) -> Held {
        let folder = self.folder(self.root, "held").await;
        let file = self.upload(folder, "held.txt", VERSIONS[0]).await.unwrap();
        self.new_version(file.id, VERSIONS[1]).await;
        Held {
            hold: self.hold(folder).await.hold.hold.id,
            folder,
            file: file.id,
        }
    }

    /// A row of one bigint.
    pub async fn number(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(self.db.pool())
            .await
            .unwrap()
    }

    pub async fn exists(&self, node: NodeId) -> bool {
        self.number(&format!("SELECT count(*) FROM nodes WHERE id = '{node}'"))
            .await
            > 0
    }

    /// What each version of `file` reads as, oldest first, with a cold key cache.
    pub async fn contents(&self, file: NodeId) -> Vec<Result<Vec<u8>, AppError>> {
        let blobs: Vec<Uuid> =
            sqlx::query_scalar("SELECT blob_id FROM versions WHERE node_id = $1 ORDER BY number")
                .bind(file.as_uuid())
                .fetch_all(self.db.pool())
                .await
                .unwrap();
        let s = &self.services;
        let keys = ContentKeys::new(s.kms.clone());
        let mut contents = Vec::new();
        for blob in blobs {
            let id = BlobId::from_uuid(blob);
            let uow = s.uow.as_ref();
            contents.push(read_blob(uow, &keys, &*self.store, self.tenant(), id).await);
        }
        contents
    }

    /// The held file is in its folder with both versions, readable, and no reference count is
    /// off.
    pub async fn assert_intact(&self, held: &Held, what: &str) {
        let file = format!(
            "SELECT count(*) FROM nodes WHERE id = '{}' AND parent_id = '{}'",
            held.file, held.folder
        );
        assert_eq!(self.number(&file).await, 1, "{what}: the held file");
        let contents = self.contents(held.file).await;
        let contents: Vec<Vec<u8>> = contents.into_iter().map(Result::unwrap).collect();
        assert_eq!(contents, VERSIONS, "{what}: the held versions");
        self.assert_counted(what).await;
    }

    /// Every blob's reference count is the number of versions that use it, plus one for a
    /// thumbnail's picture or the document of insights, and the usage counters are the sums they count.
    pub async fn assert_counted(&self, what: &str) {
        let off = "SELECT count(*) FROM blobs b WHERE b.refcount <>
                   (SELECT count(*) FROM versions v
                    WHERE v.tenant_id = b.tenant_id AND v.blob_id = b.id)
                   + (SELECT count(*) FROM thumbnails t
                      WHERE t.tenant_id = b.tenant_id AND t.blob_id = b.id)
                   + (SELECT count(*) FROM ai_insights i
                      WHERE i.tenant_id = b.tenant_id AND i.blob_id = b.id)";
        assert_eq!(self.number(off).await, 0, "{what}: reference counts");
        let drift = crate::usage_support::drift(&self.db.url).await;
        assert_eq!(drift, Vec::<String>::new(), "{what}: usage");
    }

    /// Everything a deletion changes, as one text: the rows of the tree, versions, blobs, keys,
    /// usage and outbox.
    pub async fn rows(&self) -> String {
        let mut all = String::new();
        for table in [
            "nodes",
            "versions",
            "blobs",
            "tenant_keks",
            "thumbnails",
            "ai_insights",
            "tenant_usage",
            "user_usage",
            "relationship_outbox",
        ] {
            let sql = format!(
                "SELECT coalesce(string_agg(t::text, E'\\n' ORDER BY t::text), '') FROM {table} t"
            );
            let rows: String = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .fetch_one(self.db.pool())
                .await
                .unwrap();
            all.push_str(&rows);
        }
        all
    }

    /// The audited refusals of `operation`.
    pub async fn refusals(&self, operation: &str) -> i64 {
        self.number(&format!(
            "SELECT count(*) FROM events WHERE kind = 'retention.refused' AND audited
             AND payload->>'operation' = '{operation}'"
        ))
        .await
    }

    pub async fn execute(&self, sql: String) {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(self.db.pool())
            .await
            .unwrap();
    }

    /// A folder of alice's named `name` with `folders` folders of `files` files each, every file
    /// with a version and a blob of its own (one byte, never stored), counted in her usage.
    /// Returns it and how many nodes it has, itself included.
    pub async fn big_folder(&self, name: &str, folders: i64, files: i64) -> (NodeId, i64) {
        let seeded = self.seed_tree(name, folders, (files, "file")).await;
        let top = seeded.0;
        let its_files = format!(
            "FROM nodes n JOIN nodes f ON f.id = n.parent_id
             WHERE f.parent_id = '{top}' AND n.kind = 'file'"
        );
        self.execute(format!(
            "INSERT INTO blobs (tenant_id, id, object_key, size, refcount, wrapped_dek,
                                kek_version, cipher, segment_size)
             SELECT n.tenant_id, n.id, 'seeded/' || n.id, 1, 1, '\\x00', 1,
                    'xchacha20poly1305', 65536 {its_files};
             INSERT INTO versions (tenant_id, id, node_id, number, blob_id, size, mime_type,
                                   created_by)
             SELECT n.tenant_id, n.id, n.id, 1, n.id, 1, 'text/plain', 'alice' {its_files};
             UPDATE nodes SET current_version_id = id, size = 1
             WHERE id IN (SELECT n.id {its_files});
             ANALYZE versions; ANALYZE blobs;"
        ))
        .await;
        let mut tx = self.db.pool().begin().await.unwrap();
        let tenant = self.tenant().as_uuid();
        crate::usage_support::count_seeded(&mut tx, tenant, "alice", folders * files).await;
        tx.commit().await.unwrap();
        seeded
    }

    /// Like [`Self::big_folder`] with empty folders for files.
    pub async fn big_tree(&self, name: &str, folders: i64, leaves: i64) -> (NodeId, i64) {
        self.seed_tree(name, folders, (leaves, "folder")).await
    }

    async fn seed_tree(
        &self,
        name: &str,
        folders: i64,
        (leaves, kind): (i64, &str),
    ) -> (NodeId, i64) {
        let top = self.folder(self.root, name).await;
        let below = |kind: &str, parents: &str, count: i64| {
            format!(
                "INSERT INTO nodes (tenant_id, id, drive_id, parent_id, kind, name, path, depth,
                                    created_by)
                 SELECT tenant_id, child, drive_id, id, '{kind}', 'n' || i,
                        path || text2ltree(replace(child::text, '-', '')), depth + 1, 'alice'
                 FROM (SELECT p.*, gen_random_uuid() AS child, i
                       FROM nodes p CROSS JOIN generate_series(1, {count}) i
                       WHERE {parents}) seeded;"
            )
        };
        let parents = format!("p.id = '{top}'");
        self.execute(below("folder", &parents, folders)).await;
        let parents = format!("p.parent_id = '{top}'");
        self.execute(below(kind, &parents, leaves)).await;
        self.execute("ANALYZE nodes".into()).await;
        (top, 1 + folders * (1 + leaves))
    }

    /// The blobs of `file`'s versions, oldest first.
    pub async fn blobs_of(&self, file: NodeId) -> Vec<BlobId> {
        let sql = "SELECT blob_id FROM versions WHERE node_id = $1 ORDER BY number";
        let ids: Vec<Uuid> = sqlx::query_scalar(sql)
            .bind(file.as_uuid())
            .fetch_all(self.db.pool())
            .await
            .unwrap();
        ids.into_iter().map(BlobId::from_uuid).collect()
    }

    /// The `thumbnail` job's handler with `renderer`.
    pub fn thumbnail_handler(&self, renderer: Arc<dyn ThumbnailRenderer>) -> ThumbnailJob {
        let s = &self.services;
        ThumbnailJob::new(
            s.uow.clone(),
            s.blobs.clone(),
            s.keys.clone(),
            renderer,
            s.clock.clone(),
            s.ids.clone(),
        )
    }

    /// Queues the thumbnail of `source` and runs the job with `renderer`; how it ended.
    pub async fn run_thumbnail(
        &self,
        source: BlobId,
        renderer: Arc<dyn ThumbnailRenderer>,
    ) -> Finished {
        let s = &self.services;
        let id = JobId::from_uuid(s.ids.next());
        let size = ThumbnailSize::DEFAULT;
        let job = thumbnail_job(id, self.tenant(), source, size, s.clock.now());
        let mut tx = s.uow.begin().await.unwrap();
        tx.jobs().enqueue(&job).await.unwrap();
        tx.commit().await.unwrap();
        let mut registry = JobRegistry::new();
        let handler = self.thumbnail_handler(renderer);
        registry.register(Arc::new(handler), 1).unwrap();
        let runner = JobRunner::new(
            s.uow.clone(),
            s.clock.clone(),
            Arc::new(registry),
            WorkerSettings {
                worker_id: "thumbnails".into(),
                lease: std::time::Duration::from_secs(60),
                backoff: Backoff::default(),
            },
        );
        let claimed = runner.claim().await.unwrap().expect("the job is due");
        runner.run_claimed(&claimed).await.unwrap()
    }

    /// Makes a thumbnail of `source` (whatever it holds, the decoder answers a picture) and
    /// returns its picture.
    pub async fn make_thumbnail(&self, source: BlobId) -> BlobId {
        let renderer = Arc::new(FakeThumbnailRenderer::default());
        renderer.script(Ok(picture()));
        let finished = self.run_thumbnail(source, renderer).await;
        assert_eq!(finished, Finished::Succeeded);
        self.picture_of(source).await.expect("a picture")
    }

    /// The picture of `source`'s thumbnail, if it has one.
    pub async fn picture_of(&self, source: BlobId) -> Option<BlobId> {
        let sql = "SELECT blob_id FROM thumbnails WHERE source_blob_id = $1";
        let found: Option<Option<Uuid>> = sqlx::query_scalar(sql)
            .bind(source.as_uuid())
            .fetch_optional(self.db.pool())
            .await
            .unwrap();
        found.flatten().map(BlobId::from_uuid)
    }

    /// How many thumbnail records the shard holds.
    pub async fn thumbnails(&self) -> i64 {
        self.number("SELECT count(*) FROM thumbnails").await
    }

    /// Whether blob `id`'s content reads back, with a cold key cache.
    pub async fn readable(&self, id: BlobId) -> bool {
        let keys = ContentKeys::new(self.services.kms.clone());
        let uow = self.services.uow.as_ref();
        read_blob(uow, &keys, &*self.store, self.tenant(), id)
            .await
            .is_ok()
    }

    /// Nothing derived from content is left to read: no blob that no version uses (a picture, a
    /// document) is readable, and every stored object is named by a row.
    pub async fn assert_nothing_derived(&self, what: &str) {
        let sql = "SELECT b.id FROM blobs b
                   WHERE NOT EXISTS (SELECT 1 FROM versions v
                                     WHERE v.tenant_id = b.tenant_id AND v.blob_id = b.id)";
        let derived: Vec<Uuid> = sqlx::query_scalar(sql)
            .fetch_all(self.db.pool())
            .await
            .unwrap();
        for blob in derived {
            let readable = self.readable(BlobId::from_uuid(blob)).await;
            assert!(!readable, "{what}: the derived blob {blob} is readable");
        }
        let named: Vec<String> = sqlx::query_scalar("SELECT object_key FROM blobs")
            .fetch_all(self.db.pool())
            .await
            .unwrap();
        for key in self.store.keys() {
            assert!(named.contains(&key), "{what}: {key} is named by no row");
        }
    }

    /// How many nodes `top` has, itself included.
    pub async fn nodes_left(&self, top: NodeId) -> i64 {
        let sql = format!(
            "SELECT count(*) FROM nodes n JOIN nodes t ON t.id = '{top}' WHERE n.path <@ t.path"
        );
        self.number(&sql).await
    }
}

/// What a decoder answers for any file in these tests.
pub fn picture() -> Rendering {
    Rendering::Ready(RenderedThumbnail {
        jpeg: Bytes::from_static(FAKE_JPEG),
        width: 512,
        height: 384,
    })
}

/// Something a test does while a decode runs, after the file was read and before the job
/// commits.
pub type Meanwhile = Box<dyn Fn() -> futures::future::BoxFuture<'static, ()> + Send + Sync>;

/// A decoder that reads the whole file, runs `meanwhile`, then answers a picture: a shred, a
/// delete or a collection racing the `thumbnail` job between its decode and its commit.
pub struct DecodeThen {
    pub meanwhile: Meanwhile,
}

impl std::fmt::Debug for DecodeThen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DecodeThen")
    }
}

#[async_trait::async_trait]
impl ThumbnailRenderer for DecodeThen {
    fn decoder_version(&self) -> u32 {
        1
    }

    async fn render(
        &self,
        mut source: ByteStream,
        _len: u64,
        _size: ThumbnailSize,
    ) -> Result<Rendering, AppError> {
        use futures::StreamExt as _;
        while let Some(chunk) = source.next().await {
            chunk?;
        }
        (self.meanwhile)().await;
        Ok(picture())
    }
}
