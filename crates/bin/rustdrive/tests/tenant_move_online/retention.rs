//! Moves of a tenant with retention policies and legal holds (retention task 6.1, decision R19),
//! fenced and online, while it writes. Before the move it has policies in force and one waiting,
//! an active hold on a folder (with a file in the trash and one moved out of the folder) and a
//! lifted hold:
//!
//! - before the fence the source refuses to delete held content for good, a hold placed while
//!   the online move runs included; under the fence placing one is the retryable
//!   `tenant_moving`, and it succeeds once the tenant cut over;
//! - the four retention tables arrive row for row, each with a matching checksum in the move's
//!   verification, and the same policies are in force and waiting;
//! - the destination refuses every deletion the source refused, through the use cases and with
//!   SQL as the API role. Its trash purge and version pruning take what the policies let go, and
//!   leave what a hold keeps, also the content of the hold lifted less than 7 days ago;
//! - `tenants.departed_purge` removes the held rows left on the source, and the destination still
//!   has its own.
//!
//! The fenced test needs `RUSTDRIVE_TEST_DATABASE_URL` and runs with the workspace tests
//! (`ci.yml`); the online one needs the logical pair (`online-move.yml`).

use super::*;

use rustdrive_application::confirmations::Confirmations;
use rustdrive_application::fakes::FakeClock;
use rustdrive_application::jobs::SingletonTask;
use rustdrive_application::ports::{Clock as _, SingletonLock as _};
use rustdrive_application::tenancy::departed_purge::DepartedPurge;
use rustdrive_application::usecases::keys::testing::read_blob;
use rustdrive_application::usecases::keys::{KeyManager, ShredTarget};
use rustdrive_application::usecases::legal_holds::{
    HoldOn, LiftHold, PlaceHold, lift_hold, place_hold,
};
use rustdrive_application::usecases::retention_policies::{
    PolicyView, SetPolicy, list_policies, preview_policy, set_policy,
};
use rustdrive_application::usecases::tree::{
    EmptiedTrash, TrashPurge, UpdateNode, delete_node, empty_trash, trash_node, update_node,
};
use rustdrive_application::usecases::upload::{SimpleUpload, simple_upload, target_from};
use rustdrive_application::usecases::versions::{VersionPrune, VersionRef, delete_version};
use rustdrive_domain::retention::{PolicyRules, PolicyScope, TrashPeriod};
use rustdrive_domain::{BlobId, DriveId, HoldId, Permission, VersionId};

/// The retention tables, in which the tenant has rows before it moves.
const TABLES: [&str; 4] = [
    "legal_hold_targets",
    "legal_holds",
    "retention_policies",
    "tenant_retention",
];
/// What each file says, oldest version first.
const CONTENT: [&str; 2] = ["the first version", "the second version"];
const CASE: &str = "Case 7";
const DAY: Duration = Duration::from_hours(24);

/// A tenant's files, held and free, on `s0` at first.
struct Kept {
    /// An admin who may place holds.
    ctx: RequestContext,
    /// The object store of both shards.
    store: Arc<FakeBlobStore>,
    drive: DriveId,
    root: NodeId,
    /// Under the hold "Case 7", with `file` in it.
    folder: NodeId,
    file: NodeId,
    /// Trashed from the held folder.
    trashed: NodeId,
    /// Moved out of it, so a derived target.
    moved_out: NodeId,
    /// Trashed, and its hold lifted just now.
    lifted: NodeId,
    /// Trashed in a folder whose policy keeps its trash forever.
    contract: NodeId,
    /// Held by nothing: a file with an old version, one to hold later, and one in the trash.
    free: NodeId,
    late: NodeId,
    rubbish: NodeId,
}

impl Kept {
    async fn seed(shards: &Shards, admin: &RequestContext) -> Self {
        let mut ctx = admin.clone();
        ctx.permissions.insert(Permission::AdminLegalHold);
        let drives = list_drives(&services(&shards.s0), &ctx).await.unwrap();
        let drive = &drives[0].drive;
        let nowhere = drive.root;
        let mut kept = Self {
            ctx,
            store: Arc::default(),
            drive: drive.id,
            root: drive.root,
            folder: nowhere,
            file: nowhere,
            trashed: nowhere,
            moved_out: nowhere,
            lifted: nowhere,
            contract: nowhere,
            free: nowhere,
            late: nowhere,
            rubbish: nowhere,
        };
        let s = kept.source(shards);
        kept.folder = kept.folder(&s, "held").await;
        let contracts = kept.folder(&s, "contracts").await;
        for (slot, parent, name) in [
            (&mut kept.file, kept.folder, "held.txt"),
            (&mut kept.trashed, kept.folder, "trashed.txt"),
            (&mut kept.moved_out, kept.folder, "moved out.txt"),
            (&mut kept.lifted, kept.root, "lifted.txt"),
            (&mut kept.contract, contracts, "contract.txt"),
            (&mut kept.free, kept.root, "free.txt"),
            (&mut kept.late, kept.root, "late.txt"),
            (&mut kept.rubbish, kept.root, "rubbish.txt"),
        ] {
            *slot = file(&s, &kept.ctx, parent, name).await;
        }
        kept.hold_and_trash(&s).await;
        kept.set_policies(&s, contracts).await;
        kept
    }

    fn tenant(&self) -> TenantId {
        self.ctx.tenant
    }

    /// The tenant's use cases on the shard `db` at `epoch`, through its gate.
    fn on(&self, db: &Database, epoch: PlacementEpoch) -> Services {
        Services {
            blobs: self.store.clone(),
            ..tenant_services(db, self.tenant(), epoch)
        }
    }

    fn source(&self, shards: &Shards) -> Services {
        self.on(&shards.s0, PlacementEpoch::FIRST)
    }

    fn destination(&self, shards: &Shards) -> Services {
        self.on(&shards.s1, PlacementEpoch(2))
    }

    async fn folder(&self, s: &Services, name: &str) -> NodeId {
        let cmd = CreateFolder {
            parent: self.root,
            name: name.into(),
        };
        create_folder(s, &self.ctx, cmd).await.unwrap().id
    }

    async fn hold_and_trash(&self, s: &Services) {
        self.place(s, CASE, self.folder).await.unwrap();
        let old = self.place(s, "Old case", self.lifted).await.unwrap();
        let out = UpdateNode {
            parent: Some(self.root),
            ..UpdateNode::new(self.moved_out)
        };
        update_node(s, &self.ctx, out, |_| Ok(())).await.unwrap();
        for node in [self.trashed, self.lifted, self.contract, self.rubbish] {
            trash_node(s, &self.ctx, node).await.unwrap();
        }
        self.lift(s, old, "Old case").await;
    }

    /// The tenant keeps trash for 60 days and one version, the folder `forever` its trash
    /// forever; 7 days for the tenant's trash wait for their time.
    async fn set_policies(&self, s: &Services, forever: NodeId) {
        let mut at_once = s.clone();
        at_once.settings.retention.shorten_delay = Duration::ZERO;
        let rules = |trash| PolicyRules {
            trash: Some(trash),
            version_keep_last: Some(1),
            version_keep_days: None,
        };
        let tenant = PolicyScope::Tenant;
        let folder = PolicyScope::Folder(forever);
        self.set_policy(&at_once, tenant, rules(TrashPeriod::Days(60)))
            .await;
        self.set_policy(&at_once, folder, rules(TrashPeriod::Forever))
            .await;
        self.set_policy(s, tenant, rules(TrashPeriod::Days(7)))
            .await;
    }

    async fn set_policy(&self, s: &Services, scope: PolicyScope, rules: PolicyRules) {
        let confirmations = Confirmations::default();
        let preview = preview_policy(s, &confirmations, &self.ctx, scope, rules);
        let token = preview.await.unwrap().token.map(|issued| issued.token);
        let change = SetPolicy {
            scope,
            rules,
            confirmation: token.as_deref(),
        };
        set_policy(s, &self.ctx, change).await.unwrap();
    }

    async fn policies(&self, s: &Services) -> Vec<PolicyView> {
        list_policies(s, &self.ctx).await.unwrap()
    }

    async fn place(&self, s: &Services, name: &str, on: NodeId) -> Result<HoldId, AppError> {
        let cmd = PlaceHold {
            name: name.into(),
            reason: "litigation".into(),
            targets: vec![HoldOn::Node(on)],
        };
        let placed = place_hold(s, &self.ctx, cmd).await?;
        Ok(placed.hold.hold.id)
    }

    async fn lift(&self, s: &Services, id: HoldId, name: &str) {
        let cmd = LiftHold {
            id,
            reason: "settled".into(),
            confirm_name: name.into(),
        };
        lift_hold(s, &self.ctx, cmd).await.unwrap();
    }

    /// On `shard`, which serves the tenant through `s`: every way to delete what "Case 7" and
    /// the holds on `also` keep answers `retained`, SQL as the API role is refused, and both
    /// versions of each held file still read as they were.
    async fn assert_held(&self, shards: &Shards, shard: &ShardId, s: &Services, also: &[NodeId]) {
        let held = [&[self.file, self.trashed, self.moved_out], also].concat();
        for node in held.iter().chain([&self.folder]) {
            assert_retained(delete_node(s, &self.ctx, *node).await);
        }
        let versions = versions_of(shards.pool(shard), self.file).await;
        let old = VersionRef {
            file: self.file,
            version: versions[0].0,
        };
        assert_retained(delete_version(s, &self.ctx, old).await);
        let keys = KeyManager::from_services(s);
        let (tenant, who) = (self.tenant(), &self.ctx.subject);
        let blob = ShredTarget::Blob {
            version: versions[0].0,
        };
        for target in [blob, ShredTarget::Tenant { confirm: tenant }] {
            assert_retained(keys.shred(tenant, who, target).await);
        }
        let url = &shards.urls[usize::from(*shard == s1())];
        let api = pool_as(url, "rustdrive_api").await;
        for node in &held {
            let sql = "DELETE FROM nodes WHERE tenant_id = $1 AND id = $2";
            let query = sqlx::query(sql).bind(tenant.as_uuid()).bind(node.as_uuid());
            let err = query.execute(&api).await.unwrap_err();
            let code = err.as_database_error().unwrap().code();
            assert_eq!(code.as_deref(), Some("RD002"), "{node}: {err}");
            assert_eq!(self.contents(shards, shard, s, *node).await, CONTENT);
        }
    }

    /// What each version of `node` reads as on `shard`, oldest first.
    async fn contents(
        &self,
        shards: &Shards,
        shard: &ShardId,
        s: &Services,
        node: NodeId,
    ) -> Vec<String> {
        let mut contents = Vec::new();
        for (_, blob) in versions_of(shards.pool(shard), node).await {
            let read = read_blob(&*s.uow, &s.keys, &*self.store, self.tenant(), blob);
            contents.push(String::from_utf8(read.await.unwrap()).unwrap());
        }
        contents
    }
}

/// A new file `name` in `parent` with the two versions of [`CONTENT`].
async fn file(s: &Services, ctx: &RequestContext, parent: NodeId, name: &str) -> NodeId {
    let mut target = target_from(Some(parent), Some(name.into()), None).unwrap();
    let mut stored = None;
    for text in CONTENT {
        let cmd = SimpleUpload {
            target,
            mime_type: "text/plain".into(),
            body: Box::pin(futures::stream::iter([Ok(text.into())])),
        };
        let node = simple_upload(s, ctx, cmd).await.unwrap().node.id;
        target = target_from(None, None, Some(node)).unwrap();
        stored = Some(node);
    }
    stored.unwrap()
}

/// The versions of `node` with their blobs, oldest first.
async fn versions_of(pool: &PgPool, node: NodeId) -> Vec<(VersionId, BlobId)> {
    let rows: Vec<(Uuid, Uuid)> =
        sqlx::query_as("SELECT id, blob_id FROM versions WHERE node_id = $1 ORDER BY number")
            .bind(node.as_uuid())
            .fetch_all(pool)
            .await
            .unwrap();
    rows.into_iter()
        .map(|(version, blob)| (VersionId::from_uuid(version), BlobId::from_uuid(blob)))
        .collect()
}

#[track_caller]
fn assert_retained<T: std::fmt::Debug>(deletion: Result<T, AppError>) {
    let err = deletion.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Retained, "{err:?}");
}

/// One tick of a singleton.
async fn tick(task: &dyn SingletonTask) {
    let lock = FakeSingletonLock::default();
    let mut guard = lock.try_acquire(task.name()).await.unwrap().unwrap();
    task.tick(guard.as_mut()).await.unwrap();
}

/// The trash purge and version pruning of `s1`'s worker `ahead` of now.
async fn purge_and_prune(shards: &Shards, ahead: Duration) {
    let uow = Arc::new(PgUnitOfWork::new(&shards.s1));
    let clock = Arc::new(FakeClock::default());
    clock.set(SystemClock.now() + ahead);
    tick(&TrashPurge::new(uow.clone(), clock.clone(), 30 * DAY)).await;
    tick(&VersionPrune::new(uow, clock, DAY)).await;
}

async fn exists(pool: &PgPool, node: NodeId) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM nodes WHERE id = $1)")
        .bind(node.as_uuid())
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Runs the move `id` from before its fence to its end. A hold on `late` is refused under the
/// fence and placed once the destination serves the tenant, where everything is held that was.
async fn finish_held(
    shards: &Shards,
    moves: &TenantMoves,
    id: MoveId,
    kept: &Kept,
    mut held: Vec<NodeId>,
) {
    let policies = kept.policies(&kept.source(shards)).await;
    assert!(policies[0].policy.pending.is_some(), "{policies:?}");
    refuse_a_hold_under_the_fence(shards, moves, id, kept).await;
    let rested = finish(moves, &shards.store(), "node", id).await;
    assert_eq!(rested.step, MoveStep::CleanupPending, "{rested:?}");
    assert_rows_arrived(shards, kept.tenant()).await;

    let destination = kept.destination(shards);
    assert_eq!(kept.policies(&destination).await, policies);
    kept.assert_held(shards, &s1(), &destination, &held).await;
    kept.place(&destination, "Case 9", kept.late).await.unwrap();
    held.push(kept.late);
    kept.assert_held(shards, &s1(), &destination, &held).await;
    assert_automatic_deletion(shards, kept, &destination, &held).await;
    assert_source_purged(shards, kept, &destination, &held).await;
}

async fn refuse_a_hold_under_the_fence(
    shards: &Shards,
    moves: &TenantMoves,
    id: MoveId,
    kept: &Kept,
) {
    drive_until(moves, "node", id, |m| m.step >= MoveStep::Verifying).await;
    assert_eq!(shards.residency(&s0(), kept.tenant()).await, "fenced");
    let refused = kept.place(&kept.source(shards), "Case 9", kept.late).await;
    let err = refused.unwrap_err();
    assert_eq!(err.code(), ErrorCode::TenantMoving, "{err:?}");
}

/// The destination's retention rows are the source's, and the move compared their checksums.
async fn assert_rows_arrived(shards: &Shards, tenant: TenantId) {
    let source = table_rows(shards, &s0(), tenant, &TABLES).await;
    assert_eq!(table_rows(shards, &s1(), tenant, &TABLES).await, source);
    assert_checksummed(shards, tenant, &TABLES).await;
}

/// The destination's singletons follow the moved policies and leave what is held, or was until
/// a moment ago.
async fn assert_automatic_deletion(
    shards: &Shards,
    kept: &Kept,
    destination: &Services,
    held: &[NodeId],
) {
    let pool = shards.pool(&s1());
    purge_and_prune(shards, 2 * DAY).await;
    let free = kept.contents(shards, &s1(), destination, kept.free).await;
    assert_eq!(free, CONTENT[1..], "the old version was pruned");
    assert!(exists(pool, kept.rubbish).await, "60 days are in force");
    // The waiting policy came into force on the destination.
    purge_and_prune(shards, 11 * DAY).await;
    assert!(!exists(pool, kept.rubbish).await, "7 days are");
    purge_and_prune(shards, 400 * DAY).await;
    kept.assert_held(shards, &s1(), destination, held).await;
    // The lifted and the contract are still in the trash, and a person may delete them at once.
    let emptied = empty_trash(destination, &kept.ctx, kept.drive).await;
    assert_eq!(emptied.unwrap(), EmptiedTrash { items: 2, kept: 1 });
}

/// The source forgets the tenant, held rows too, once its rows were kept long enough.
async fn assert_source_purged(
    shards: &Shards,
    kept: &Kept,
    destination: &Services,
    held: &[NodeId],
) {
    let tenant = kept.tenant();
    sqlx::query(
        "UPDATE tenant_residency SET changed_at = changed_at - interval '2 days',
                                     departed_at = departed_at - interval '2 days'
         WHERE tenant_id = $1",
    )
    .bind(tenant.as_uuid())
    .execute(shards.s0.pool())
    .await
    .unwrap();
    let purge = DepartedPurge::new(Arc::new(shards.mover().await), s0(), 50);
    tick(&purge.holding_sources(shards.store())).await;
    let tables = [&TABLES[..], &["nodes", "versions", "blobs", "tenant_keks"]].concat();
    for (table, rows) in table_rows(shards, &s0(), tenant, &tables).await {
        assert_eq!(rows, Value::Array(vec![]), "{table} on the source");
    }
    assert_eq!(shards.residency(&s0(), tenant).await, "departed");
    kept.assert_held(shards, &s1(), destination, held).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fenced_move_keeps_policies_and_holds_in_force() {
    let Some(shards) = Shards::local().await else {
        return;
    };
    let writing = Writing::start(&shards, "org-a").await;
    let kept = Kept::seed(&shards, &writing.admin).await;
    let source = kept.source(&shards);
    kept.assert_held(&shards, &s0(), &source, &[]).await;
    let moves = shards.node(None, shards.store(), quick()).await;
    let request = MoveRequest {
        mode: MoveModeRequest::Fenced,
        verify: None,
        force: false,
    };
    let org = OrgId::new("org-a");
    let started = moves.start_with(&org, &s1(), &request, "test").await;
    let id = started.unwrap().id;
    Box::pin(finish_held(&shards, &moves, id, &kept, vec![])).await;
    let ledger = writing.stop().await;
    assert_moved(&shards, kept.tenant(), &ledger, "held, fenced").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_online_move_keeps_policies_and_holds_in_force() {
    let Some(pair) = Pair::from_env() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let shards = pair.shards().await;
    Box::pin(finally(online_held(&pair, &shards), shards.scrub())).await;
}

/// A hold placed while the move follows the source is in force there at once, and arrives.
async fn online_held(pair: &Pair, shards: &Shards) {
    let writing = Writing::start(shards, "org-a").await;
    let kept = Kept::seed(shards, &writing.admin).await;
    let source = kept.source(shards);
    let new = file(&source, &kept.ctx, kept.root, "held while moving.txt").await;
    let moves = shards.node(pair, shards.store(), quick()).await;
    // `full`: the final verification compares every table's checksum, not only its count.
    let id = start(&moves, "org-a", VerifyMode::Full).await.id;
    drive_until(&moves, "node", id, |m| m.step >= MoveStep::CatchingUp).await;
    assert_eq!(shards.residency(&s0(), kept.tenant()).await, "active");
    kept.place(&source, "Case 8", new).await.unwrap();
    kept.assert_held(shards, &s0(), &source, &[new]).await;

    finish_held(shards, &moves, id, &kept, vec![new]).await;
    let ledger = writing.stop().await;
    assert_moved(shards, kept.tenant(), &ledger, "held, online").await;
}
