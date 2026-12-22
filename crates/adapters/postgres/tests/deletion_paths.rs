//! Every row of the deletion-path table (`scripts/deletion_paths.toml`, retention R5) run
//! against held content on PostgreSQL, where the triggers stand behind the gate. Each row gets
//! a fresh shard with a held folder, must end as its `gate` says, and must leave the held file,
//! its versions and its reference counts as they were. A row without a case fails.
//!
//! `scripts/check_deletion_paths.py` makes sure that no deletion in the code is missing from the
//! table. Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser); skipped otherwise.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod holds_support;
mod moves_support;
mod usage_support;

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use rustdrive_application::content::gc::{
    BlobGc, BlobReconcile, GcDeps, GcMode, GcSettings, NoHolds,
};
use rustdrive_application::credentials::{CredentialScope, Principal};
use rustdrive_application::fakes::{
    EICAR, FakeIpfs, FakeModelGateway, FakeSingletonLock, FakeVirusScan,
};
use rustdrive_application::jobs::{
    Backoff, Finished, JobHandler, JobRegistry, JobRunner, SingletonTask, WorkerSettings,
};
use rustdrive_application::ports::blob_store::ByteStream;
use rustdrive_application::ports::model_gateway::GatewayError;
use rustdrive_application::ports::tenant_mover::TenantMover;
use rustdrive_application::ports::{Clock, NewPolicyRevision, SingletonLock};
use rustdrive_application::publishing::Publishing;
use rustdrive_application::usecases::ai::testing::SlowGateway;
use rustdrive_application::usecases::ai::{
    PurgeCause, delete_insights, purge_insights, withdraw_consent,
};
use rustdrive_application::usecases::annotations::{
    AnnotationRef, CreateAnnotation, create_annotation, delete_annotation,
};
use rustdrive_application::usecases::changes::purge::EventPurge;
use rustdrive_application::usecases::comments::{NewComment, create_comment, delete_comment};
use rustdrive_application::usecases::file_requests::{
    NewFileRequest, RequestUploadCmd, create_request, delete_request, upload_to_request,
};
use rustdrive_application::usecases::ipfs::pin::{IpfsJobPorts, PinJob, request_pin};
use rustdrive_application::usecases::ipfs::sweep::OrphanSweep;
use rustdrive_application::usecases::ipfs::unpin::{UnpinJob, request_unpin};
use rustdrive_application::usecases::keys::{KeyManager, RotationJob, ShredTarget};
use rustdrive_application::usecases::links::{CreateLink, create_link, revoke_link};
use rustdrive_application::usecases::s3_multipart::{
    CompleteMultipart, Deleted, MultipartExpiry, NewMultipart, NewPart, ObjectMetadata,
    RequestedPart, UploadRef, abort_multipart, complete_multipart, create_multipart, delete_key,
    upload_part,
};
use rustdrive_application::usecases::thumbnails::{PURGE_BATCH, purge_thumbnails};
use rustdrive_application::usecases::tree::{
    EmptiedTrash, TrashPurge, delete_node, empty_trash, get_node, merge_safe_save, restore_node,
    trash_node,
};
use rustdrive_application::usecases::upload::{
    CreateUpload, UploadExpiry, create_upload, set_confidential, target_from, terminate_upload,
};
use rustdrive_application::usecases::versions::{VersionPrune, VersionRef, delete_version};
use rustdrive_application::usecases::virus_scan::{QuarantineSweep, VirusScanJob};
use rustdrive_application::{AppError, BlobStore, ErrorCode};
use rustdrive_domain::retention::{PolicyRules, PolicyScope};
use rustdrive_domain::{
    BlobId, KeyId, LinkRole, Node, NodeId, Permission, PolicyId, SubjectId, Trash, UploadLimits,
    VersionId,
};
use serde_json::json;
use uuid::Uuid;

use holds_support::{DecodeThen, Held, Meanwhile, Stack, VERSIONS, stack};
use moves_support::{
    api_conn, chain, count, mover, seed, set_residency, shard, shard_db, sqlstate,
    tables_with_rows, tenant,
};

const DAY: Duration = Duration::from_hours(24);
/// The WebDAV safe-save window.
const WINDOW: Duration = Duration::from_secs(30);

/// How a row treated the held content; the names are the table's `gate` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Refuse,
    Skip,
    Allow,
    Unreachable,
}

impl Outcome {
    fn gate(self) -> &'static str {
        match self {
            Outcome::Refuse => "refuse",
            Outcome::Skip => "skip",
            Outcome::Allow => "allow",
            Outcome::Unreachable => "unreachable",
        }
    }
}

/// A row of `scripts/deletion_paths.toml`.
#[derive(Debug, Default)]
struct Row {
    id: String,
    gate: String,
    pending: bool,
}

/// The table's rows; the script checks the file itself.
fn table() -> Vec<Row> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../scripts/deletion_paths.toml"
    );
    let text = std::fs::read_to_string(path).unwrap();
    let mut rows: Vec<Row> = Vec::new();
    for line in text.lines() {
        if line.starts_with("[[") {
            rows.push(Row::default());
        }
        let (Some((key, value)), Some(row)) = (line.split_once(" = "), rows.last_mut()) else {
            continue;
        };
        let value = value.trim_matches('"').to_owned();
        match key {
            "id" => row.id = value,
            "gate" => row.gate = value,
            "pending" => row.pending = true,
            _ => {}
        }
    }
    rows.retain(|r| !r.id.is_empty());
    rows
}

/// Runs the row's case; `None` when it has none.
async fn run(id: &str, s: &Stack, held: &Held) -> Option<Outcome> {
    if let Some(outcome) = run_on_files(id, s, held).await {
        return Some(outcome);
    }
    if let Some(outcome) = run_on_keys_and_objects(id, s, held).await {
        return Some(outcome);
    }
    run_on_rows(id, s, held).await
}

async fn run_on_files(id: &str, s: &Stack, held: &Held) -> Option<Outcome> {
    Some(match id {
        "P1" => trash(s, held).await,
        "P2" => s3_delete(s, held).await,
        "P3" => webdav_delete(s, held).await,
        "P4" => safe_save(s, held).await,
        "P5" => permanent_delete(s, held).await,
        "P6" => emptying(s, held).await,
        "P7" => trash_purge(s, held).await,
        "P8" => resumed_delete(s, held).await,
        "P9" => version_delete(s, held).await,
        "P11" => infected_upload(s, held).await,
        "P12" => stale_quarantine(s, held).await,
        "P13" => undone_creation(s, held).await,
        "P14" => undone_request_upload(s, held).await,
        _ => return None,
    })
}

async fn run_on_keys_and_objects(id: &str, s: &Stack, held: &Held) -> Option<Outcome> {
    Some(match id {
        "P15" => shredded_blob(s, held).await,
        "P16" => shredded_tenant(s, held).await,
        "P17" => rotation(s, held).await,
        "P18" => collected_blob(s, held).await,
        "P19" => orphaned_object(s).await,
        "P20" => discarded_staging(s, held).await,
        "P21" => rejected_request_upload(s, held).await,
        "P22" => expired_upload(s, held).await,
        "P23" => multipart(s).await,
        _ => return None,
    })
}

async fn run_on_rows(id: &str, s: &Stack, held: &Held) -> Option<Outcome> {
    Some(match id {
        "P10" => version_prune(s, held).await,
        "P24" => departed_purge().await,
        "P25" => repeated_copy().await,
        "P26" => access_rows(s, held).await,
        "P27" => unpinned(s, held).await,
        "P28" => annotations(s, held).await,
        "P29" => event_purge(s).await,
        "P30" => tenant_rows(s, held).await,
        "P32" => purged_thumbnails(s, held).await,
        "P33" => uncommitted_thumbnail(s).await,
        "P34" => purged_insights(s, held).await,
        "P35" => uncommitted_insights(s).await,
        "P36" => ineligible_insights(s, held).await,
        _ => return None,
    })
}

#[tokio::test]
async fn every_deletion_path_treats_held_content_as_the_table_says() {
    if stack().await.is_none() {
        return;
    }
    let rows = table();
    assert!(rows.len() >= 35, "{}", rows.len());
    for row in rows {
        let s = stack().await.unwrap();
        let held = s.held_folder().await;
        s.assert_intact(&held, "before").await;
        let outcome = run(&row.id, &s, &held).await;
        if row.pending {
            assert_eq!(outcome, None, "{}: not pending any more", row.id);
            continue;
        }
        let outcome = outcome.unwrap_or_else(|| panic!("{} has no case", row.id));
        assert_eq!(outcome.gate(), row.gate, "{}", row.id);
        s.assert_intact(&held, &row.id).await;
    }
}

/// A file outside every hold.
async fn free_file(s: &Stack, name: &str) -> Node {
    s.upload(s.root, name, b"free to go").await.unwrap()
}

async fn trashed(s: &Stack, node: NodeId) -> bool {
    let sql = format!("SELECT count(*) FROM nodes WHERE id = '{node}' AND trashed_at IS NOT NULL");
    s.number(&sql).await > 0
}

/// `deletion` answers `retained`, changes no row and records `operation`.
async fn refused<T: std::fmt::Debug>(
    s: &Stack,
    operation: &str,
    deletion: impl Future<Output = Result<T, AppError>>,
) -> Outcome {
    let before = s.rows().await;
    let err = deletion.await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Retained, "{err:?}");
    assert_eq!(s.rows().await, before, "{operation}");
    assert_eq!(s.refusals(operation).await, 1);
    Outcome::Refuse
}

async fn tick(task: &dyn SingletonTask) {
    let lock = FakeSingletonLock::default();
    let mut guard = lock.try_acquire(task.name()).await.unwrap().unwrap();
    task.tick(guard.as_mut()).await.unwrap();
}

fn body(data: &'static [u8]) -> ByteStream {
    Box::pin(futures::stream::iter([Ok(Bytes::from_static(data))]))
}

/// Alice through an S3 or WebDAV credential.
fn principal(s: &Stack) -> Principal {
    Principal {
        ctx: s.alice.clone(),
        scope: CredentialScope::UNRESTRICTED,
        key_id: KeyId::generate(&[7; KeyId::RANDOM_BYTES]),
    }
}

async fn root_node(s: &Stack) -> Node {
    get_node(&s.services, &s.alice, s.root).await.unwrap().node
}

// --- the trash ---------------------------------------------------------------------------------

async fn trash(s: &Stack, held: &Held) -> Outcome {
    trash_node(&s.services, &s.alice, held.folder)
        .await
        .unwrap();
    assert!(trashed(s, held.file).await);
    restore_node(&s.services, &s.alice, held.folder)
        .await
        .unwrap();
    assert!(!trashed(s, held.file).await);
    Outcome::Allow
}

async fn s3_delete(s: &Stack, held: &Held) -> Outcome {
    let (root, alice) = (root_node(s).await, principal(s));
    let deleted = delete_key(&s.services, &alice, &root, "held/held.txt", "s3.delete").await;
    assert_eq!(deleted.unwrap(), Deleted::Trashed);
    assert!(trashed(s, held.file).await);
    Outcome::Allow
}

/// What `fs/tree.rs::remove` of the WebDAV interface does with a DELETE.
async fn webdav_delete(s: &Stack, held: &Held) -> Outcome {
    let file = get_node(&s.services, &s.alice, held.file).await.unwrap();
    let merged = merge_safe_save(&s.services, &s.alice, &file.node, WINDOW).await;
    assert!(!merged.unwrap());
    trash_node(&s.services, &s.alice, held.file).await.unwrap();
    assert!(trashed(s, held.file).await);
    Outcome::Allow
}

/// A safe save of `a.md` in `folder` up to the DELETE of its backup; whether it merged, with the
/// backup and the saved file.
async fn saved_safely(s: &Stack, folder: NodeId) -> (bool, NodeId, NodeId) {
    let original = s.upload(folder, "a.md", b"original").await.unwrap();
    s.rename(original.id, "a.md.bak").await;
    let saved = s.upload(folder, "a.md", b"saved").await.unwrap();
    let backup = get_node(&s.services, &s.alice, original.id).await.unwrap();
    let merged = merge_safe_save(&s.services, &s.alice, &backup.node, WINDOW).await;
    (merged.unwrap(), original.id, saved.id)
}

async fn safe_save(s: &Stack, held: &Held) -> Outcome {
    let (merged, backup, saved) = saved_safely(s, held.folder).await;
    assert!(!merged);
    for (node, content) in [(backup, b"original".as_slice()), (saved, b"saved")] {
        let contents = s.contents(node).await;
        assert_eq!(contents.len(), 1, "no version was reassigned");
        assert_eq!(contents[0].as_ref().unwrap(), content);
    }
    let free = s.folder(s.root, "free").await;
    let (merged, _, saved) = saved_safely(s, free).await;
    assert!(merged && !s.exists(saved).await);
    Outcome::Skip
}

async fn permanent_delete(s: &Stack, held: &Held) -> Outcome {
    let delete = delete_node(&s.services, &s.alice, held.folder);
    refused(s, "node.delete", delete).await
}

async fn emptying(s: &Stack, held: &Held) -> Outcome {
    let free = free_file(s, "free.txt").await;
    for node in [held.folder, free.id] {
        trash_node(&s.services, &s.alice, node).await.unwrap();
    }
    let emptied = empty_trash(&s.services, &s.alice, s.drive).await.unwrap();
    assert_eq!(emptied, EmptiedTrash { items: 1, kept: 1 });
    assert!(!s.exists(free.id).await);
    assert_eq!(s.refusals("trash.empty").await, 1);
    Outcome::Skip
}

async fn purge(s: &Stack) {
    let (uow, clock) = (s.services.uow.clone(), s.clock.clone());
    tick(&TrashPurge::new(uow, clock, 30 * DAY)).await;
}

async fn trash_purge(s: &Stack, held: &Held) -> Outcome {
    let free = free_file(s, "free.txt").await;
    for node in [held.folder, free.id] {
        trash_node(&s.services, &s.alice, node).await.unwrap();
    }
    s.clock.advance(31 * DAY);
    purge(s).await;
    assert!(!s.exists(free.id).await);
    assert!(trashed(s, held.file).await);
    Outcome::Skip
}

/// Both folders as a delete that stopped after a part leaves them.
async fn resumed_delete(s: &Stack, held: &Held) -> Outcome {
    let free = s.folder(s.root, "free").await;
    for top in [held.folder, free] {
        let trash = Trash {
            at: time::OffsetDateTime::now_utc(),
            by: SubjectId::new("alice"),
            root: top,
        };
        let mut tx = s.services.uow.begin().await.unwrap();
        tx.tree()
            .trash_subtree(s.tenant(), top, &trash)
            .await
            .unwrap();
        tx.tree().mark_purging(s.tenant(), top).await.unwrap();
        tx.commit().await.unwrap();
    }
    purge(s).await;
    assert!(!s.exists(free).await);
    let purging = format!(
        "SELECT count(*) FROM nodes WHERE purging AND id = '{}'",
        held.folder
    );
    assert_eq!(s.number(&purging).await, 1, "stays purging");
    Outcome::Skip
}

async fn version_delete(s: &Stack, held: &Held) -> Outcome {
    let first: Uuid =
        sqlx::query_scalar("SELECT id FROM versions WHERE node_id = $1 AND number = 1")
            .bind(held.file.as_uuid())
            .fetch_one(s.db.pool())
            .await
            .unwrap();
    let target = VersionRef {
        file: held.file,
        version: VersionId::from_uuid(first),
    };
    let delete = delete_version(&s.services, &s.alice, target);
    refused(s, "version.delete", delete).await
}

/// A held and a free file, both with old versions, when the policy keeps one.
async fn version_prune(s: &Stack, held: &Held) -> Outcome {
    let free = free_file(s, "free.txt").await;
    s.new_version(free.id, b"second").await;
    let now = s.clock.now();
    let keep_one = NewPolicyRevision {
        id: PolicyId::from_uuid(Uuid::now_v7()),
        tenant: s.tenant(),
        scope: PolicyScope::Tenant,
        rules: PolicyRules {
            trash: None,
            version_keep_last: Some(1),
            version_keep_days: None,
        },
        effective_at: now,
        created_by: SubjectId::new("admin"),
        created_at: now,
    };
    let mut tx = s.services.uow.begin().await.unwrap();
    tx.retention().add_policy(&keep_one).await.unwrap();
    tx.commit().await.unwrap();
    s.clock.advance(DAY);

    let prune = VersionPrune::new(s.services.uow.clone(), s.clock.clone(), DAY);
    tick(&prune).await;

    assert_eq!(s.contents(free.id).await.len(), 1, "pruned");
    assert_eq!(s.contents(held.file).await.len(), VERSIONS.len());
    Outcome::Skip
}

// --- quarantine and compensations ---------------------------------------------------------------

/// An upload into the held folder that still waits for its scan.
async fn quarantined(s: &Stack, held: &Held, data: &'static [u8]) -> NodeId {
    let node = s.upload(held.folder, "upload.txt", data).await.unwrap().id;
    let mut tx = s.services.uow.begin().await.unwrap();
    tx.tree().quarantine(s.tenant(), node).await.unwrap();
    tx.commit().await.unwrap();
    node
}

async fn infected_upload(s: &Stack, held: &Held) -> Outcome {
    let node = quarantined(s, held, EICAR.as_bytes()).await;
    let job = VirusScanJob::new(
        s.services.uow.clone(),
        s.services.blobs.clone(),
        s.services.keys.clone(),
        Arc::new(FakeVirusScan::default()),
    );
    let mut registry = JobRegistry::new();
    registry.register(Arc::new(job), 1).unwrap();
    enqueue(
        s,
        "virus_scan",
        json!({ "node": node.as_uuid().to_string() }),
    )
    .await;
    drain(s, registry).await;
    assert!(!s.exists(node).await);
    Outcome::Allow
}

async fn stale_quarantine(s: &Stack, held: &Held) -> Outcome {
    let node = quarantined(s, held, b"never scanned").await;
    s.clock.advance(2 * DAY);
    let (uow, clock) = (s.services.uow.clone(), s.clock.clone());
    tick(&QuarantineSweep::new(uow, clock, DAY)).await;
    assert!(!s.exists(node).await);
    Outcome::Allow
}

/// The graph is down, so the upload is undone, except where a hold covers it.
async fn undone_creation(s: &Stack, held: &Held) -> Outcome {
    let named = |name: &'static str| async move {
        let sql = format!("SELECT count(*) FROM nodes WHERE name = '{name}'");
        s.number(&sql).await
    };
    s.graph.set_unavailable(true);
    for (folder, name) in [(held.folder, "kept.txt"), (s.root, "gone.txt")] {
        let err = s.upload(folder, name, b"new").await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unavailable);
    }
    assert_eq!((named("kept.txt").await, named("gone.txt").await), (1, 0));
    assert_eq!(s.refusals("creation.undo").await, 1);
    Outcome::Skip
}

/// The secret of a new file request on the held folder that takes at most `max` bytes a file.
async fn request_secret(s: &Stack, held: &Held, max: Option<u64>) -> [u8; 32] {
    let cmd = NewFileRequest {
        folder: held.folder,
        title: "Receipts".into(),
        instructions: None,
        limits: UploadLimits {
            max_file_bytes: max,
            ..UploadLimits::default()
        },
        require_sign_in: false,
        expires_at: None,
    };
    let created = create_request(&s.services, &s.alice, cmd).await.unwrap();
    let secret = URL_SAFE_NO_PAD.decode(created.token).unwrap();
    secret.try_into().unwrap()
}

async fn send(s: &Stack, secret: [u8; 32], data: &'static [u8]) -> Result<NodeId, AppError> {
    let cmd = RequestUploadCmd {
        secret,
        client_ip: None,
        name: "receipt.txt".into(),
        uploader_name: Some("Ann".into()),
        declared_type: None,
        body: body(data),
        routed_to: None,
    };
    let received = upload_to_request(&s.services, None, cmd).await?;
    Ok(received.node)
}

async fn undone_request_upload(s: &Stack, held: &Held) -> Outcome {
    let secret = request_secret(s, held, None).await;
    // The uploader's subfolder exists then: only the file's own relationship is at stake.
    send(s, secret, b"first").await.unwrap();
    s.graph.set_unavailable(true);
    let err = send(s, secret, b"second").await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    let left = "SELECT count(*) FROM nodes WHERE quarantined";
    assert_eq!(s.number(left).await, 1, "only the first is left");
    Outcome::Allow
}

// --- keys --------------------------------------------------------------------------------------

/// The shred is refused before anything changes, the held content's thumbnail included
/// (`refused` compares the `thumbnails` rows too).
async fn shredded_blob(s: &Stack, held: &Held) -> Outcome {
    let picture = s.make_thumbnail(s.blobs_of(held.file).await[0]).await;
    let twin = s.upload(s.root, "twin.txt", VERSIONS[0]).await.unwrap();
    let blobs = format!(
        "SELECT count(DISTINCT blob_id) FROM versions
         WHERE node_id = '{}' OR (node_id = '{}' AND number = 1)",
        twin.id, held.file
    );
    assert_eq!(s.number(&blobs).await, 1, "one blob for both files");
    let document = s.make_insights(twin.id).await;
    let version = twin.current_version.unwrap();
    let manager = KeyManager::from_services(&s.services);
    let actor = SubjectId::new("keys");
    let shred = manager.shred(s.tenant(), &actor, ShredTarget::Blob { version });
    let outcome = refused(s, "keys.shred_blob", shred).await;
    assert!(s.readable(picture).await, "the thumbnail stays readable");
    assert!(s.readable(document).await, "and so do the insights");
    outcome
}

async fn shredded_tenant(s: &Stack, held: &Held) -> Outcome {
    let document = s.make_insights(held.file).await;
    let confirm = s.tenant();
    let manager = KeyManager::from_services(&s.services);
    let actor = SubjectId::new("keys");
    let shred = manager.shred(confirm, &actor, ShredTarget::Tenant { confirm });
    let outcome = refused(s, "keys.shred_tenant", shred).await;
    assert!(s.readable(document).await, "the insights stay readable");
    outcome
}

/// A rotation re-wraps the held keys. It destroys a blob only when the blob's own key was shredded,
/// which P16 refuses; done anyway, the database refuses it.
async fn rotation(s: &Stack, held: &Held) -> Outcome {
    let manager = KeyManager::from_services(&s.services);
    let actor = SubjectId::new("keys");
    manager.start_rotation(s.tenant(), &actor).await.unwrap();
    let mut registry = JobRegistry::new();
    let job = RotationJob::new(KeyManager::from_services(&s.services));
    registry.register(Arc::new(job), 1).unwrap();
    drain(s, registry).await;
    let behind = "SELECT count(*) FROM blobs WHERE kek_version <> 2";
    assert_eq!(s.number(behind).await, 0, "every key was re-wrapped");
    let blob: Uuid = sqlx::query_scalar("SELECT blob_id FROM versions WHERE node_id = $1 LIMIT 1")
        .bind(held.file.as_uuid())
        .fetch_one(s.db.pool())
        .await
        .unwrap();
    let mut tx = s.services.uow.begin().await.unwrap();
    let destroyed = tx.blobs().destroy(s.tenant(), BlobId::from_uuid(blob));
    assert_eq!(destroyed.await.unwrap_err().code(), ErrorCode::Retained);
    Outcome::Unreachable
}

// --- stored objects -----------------------------------------------------------------------------

/// What the collector needs, with a clock past every grace period.
fn gc(s: &Stack) -> GcDeps {
    s.clock.advance(60 * DAY);
    GcDeps {
        uow: s.services.uow.clone(),
        store: s.services.blobs.clone(),
        clock: s.clock.clone(),
        holds: Arc::new(NoHolds),
        settings: GcSettings {
            mode: GcMode::Enforce,
            ..GcSettings::default()
        },
    }
}

/// `derived`: the source's thumbnail and the document of its insights.
async fn assert_collected_with_its_derived(s: &Stack, source: BlobId, derived: [BlobId; 2]) {
    let rows = format!("SELECT count(*) FROM blobs WHERE id = '{source}'");
    assert_eq!(s.number(&rows).await, 0, "the content is collected");
    assert_eq!(s.picture_of(source).await, None, "with its thumbnail");
    let records = format!("SELECT count(*) FROM ai_insights WHERE source_blob_id = '{source}'");
    assert_eq!(s.number(&records).await, 0, "and its insights");
    for blob in derived {
        assert!(!s.readable(blob).await, "which are unreadable");
    }
}

/// Makes a thumbnail of `file`'s first version and insights of its current one: the picture and
/// the document.
async fn derive(s: &Stack, file: NodeId) -> [BlobId; 2] {
    let picture = s.make_thumbnail(s.blobs_of(file).await[0]).await;
    [picture, s.make_insights(file).await]
}

/// GC collects a free file's content with its thumbnail and insights; the held versions stay
/// referenced, so theirs stay too (thumbnails TH8, ai-metadata-pipeline AI10).
async fn collected_blob(s: &Stack, held: &Held) -> Outcome {
    let [picture, document] = derive(s, held.file).await;
    let free = free_file(s, "free.txt").await;
    let source = s.blobs_of(free.id).await[0];
    let derived = derive(s, free.id).await;
    delete_node(&s.services, &s.alice, free.id).await.unwrap();
    BlobGc::new(gc(s)).run_once().await.unwrap();
    assert_collected_with_its_derived(s, source, derived).await;
    assert_eq!((s.thumbnails().await, s.insights().await), (1, 1));
    let readable = (s.readable(picture).await, s.readable(document).await);
    assert_eq!(readable, (true, true), "what the held content has stays");
    Outcome::Allow
}

async fn orphaned_object(s: &Stack) -> Outcome {
    let named: String = sqlx::query_scalar("SELECT object_key FROM blobs LIMIT 1")
        .fetch_one(s.db.pool())
        .await
        .unwrap();
    let (folder, _) = named.rsplit_once('/').unwrap();
    let orphan = format!("{folder}/{}", "0".repeat(64));
    s.store.put(&orphan, body(b"x"), 1).await.unwrap();
    let (named, reconcile) = (s.store.keys().len() - 1, BlobReconcile::new(gc(s)));
    reconcile.run_once().await.unwrap();
    s.clock.advance(60 * DAY);
    reconcile.run_once().await.unwrap();
    assert!(!s.store.keys().contains(&orphan));
    assert_eq!(s.store.keys().len(), named);
    Outcome::Allow
}

async fn resumable(s: &Stack, held: &Held) -> rustdrive_domain::UploadId {
    let cmd = CreateUpload {
        target: target_from(Some(held.folder), Some("big.bin".into()), None).unwrap(),
        length: 10,
        mime_type: "application/octet-stream".into(),
    };
    let created = create_upload(&s.services, &s.alice, cmd).await;
    created.unwrap().id
}

/// The same content again is a reference to the held blob: only its staged copy goes.
async fn discarded_staging(s: &Stack, held: &Held) -> Outcome {
    let objects = s.store.keys();
    s.upload(s.root, "twin.txt", VERSIONS[0]).await.unwrap();
    assert_eq!(s.store.keys(), objects);
    let upload = resumable(s, held).await;
    terminate_upload(&s.services, &s.alice, upload)
        .await
        .unwrap();
    assert_eq!(s.store.keys(), objects);
    assert_eq!(s.number("SELECT count(*) FROM uploads").await, 0);
    Outcome::Allow
}

async fn rejected_request_upload(s: &Stack, held: &Held) -> Outcome {
    let secret = request_secret(s, held, Some(4)).await;
    let objects = s.store.keys();
    let err = send(s, secret, b"too large for this request").await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::PayloadTooLarge);
    assert_eq!(s.store.keys(), objects);
    Outcome::Allow
}

async fn expired_upload(s: &Stack, held: &Held) -> Outcome {
    resumable(s, held).await;
    s.clock.advance(30 * DAY);
    let (uow, blobs) = (s.services.uow.clone(), s.services.blobs.clone());
    tick(&UploadExpiry::new(uow, blobs, s.clock.clone())).await;
    assert_eq!(s.number("SELECT count(*) FROM uploads").await, 0);
    Outcome::Allow
}

/// A multipart upload of `key` with its one part.
async fn parts(s: &Stack, key: &str) -> CompleteMultipart {
    let (root, alice) = (root_node(s).await, principal(s));
    let cmd = NewMultipart {
        root,
        key: key.into(),
        mime_type: None,
        metadata: ObjectMetadata::default(),
        expiry: DAY,
    };
    let created = create_multipart(&s.services, &alice, cmd).await.unwrap();
    let upload = UploadRef {
        upload: created.id,
        root: s.root,
        key: key.into(),
    };
    let part = NewPart {
        upload: upload.clone(),
        number: 1,
        body: body(b"a part"),
    };
    let stored = upload_part(&s.services, &alice, part).await.unwrap();
    CompleteMultipart {
        upload,
        parts: vec![RequestedPart {
            number: 1,
            etag: stored.etag,
        }],
    }
}

async fn multipart(s: &Stack) -> Outcome {
    let (alice, objects) = (principal(s), s.store.keys());
    let aborted = parts(s, "held/aborted").await;
    abort_multipart(&s.services, &alice, &aborted.upload)
        .await
        .unwrap();
    parts(s, "held/expired").await;
    s.clock.advance(2 * DAY);
    let (uow, blobs) = (s.services.uow.clone(), s.services.blobs.clone());
    tick(&MultipartExpiry::new(uow, blobs, s.clock.clone())).await;
    assert_eq!(s.store.keys(), objects, "both uploads' parts are gone");
    let completed = parts(s, "held/completed").await;
    complete_multipart(&s.services, &alice, completed)
        .await
        .unwrap();
    assert_eq!(
        s.store.keys().len(),
        objects.len() + 1,
        "its part gave way to the file's object"
    );
    Outcome::Allow
}

// --- moves between shards -----------------------------------------------------------------------

/// The seeded tenant has a hold on its file; the shard it left forgets it all the same.
async fn departed_purge() -> Outcome {
    let db = shard_db().await.unwrap();
    seed(&db, tenant(1), 3).await;
    assert_eq!(count(&db, "legal_holds", tenant(1)).await, 1);
    let mover = mover(&[("s0", &db)], DAY).await;
    set_residency(&db, tenant(1), "departed", 2 * DAY).await;
    let s0 = shard("s0");
    let purge = || mover.purge_departed(&s0, tenant(1), 1000);
    while !purge().await.unwrap().done {}
    assert_eq!(tables_with_rows(&db, tenant(1)).await, Vec::<&str>::new());
    Outcome::Allow
}

/// The second copy deletes what the first one left, held rows too, and writes it again.
async fn repeated_copy() -> Outcome {
    let (from, to) = (shard_db().await.unwrap(), shard_db().await.unwrap());
    seed(&from, tenant(1), 3).await;
    set_residency(&from, tenant(1), "fenced", Duration::ZERO).await;
    set_residency(&to, tenant(1), "importing", Duration::ZERO).await;
    let mover = mover(&[("s0", &from), ("s1", &to)], DAY).await;
    for _ in 0..2 {
        for table in mover.tables() {
            mover
                .copy_table(&shard("s0"), &shard("s1"), tenant(1), &table)
                .await
                .unwrap();
        }
        assert_eq!(count(&to, "nodes", tenant(1)).await, 3);
        assert_eq!(count(&to, "legal_hold_targets", tenant(1)).await, 2);
    }
    Outcome::Allow
}

// --- what is not content ------------------------------------------------------------------------

async fn access_rows(s: &Stack, held: &Held) -> Outcome {
    let cmd = CreateLink {
        node: held.file,
        role: LinkRole::View,
        expires_at: None,
        password: None,
        max_downloads: None,
    };
    let link = create_link(&s.services, &s.alice, cmd).await.unwrap().link;
    revoke_link(&s.services, &s.alice, link.id).await.unwrap();
    let secret = request_secret(s, held, None).await;
    let received = send(s, secret, b"received").await.unwrap();
    let request: Uuid = sqlx::query_scalar("SELECT id FROM file_requests")
        .fetch_one(s.db.pool())
        .await
        .unwrap();
    let request = rustdrive_domain::FileRequestId::from_uuid(request);
    delete_request(&s.services, &s.alice, request)
        .await
        .unwrap();
    assert!(s.exists(received).await, "received files stay");
    Outcome::Allow
}

async fn unpinned(s: &Stack, held: &Held) -> Outcome {
    let publishing = Publishing {
        ipfs: Some(Arc::new(FakeIpfs::default())),
        remote_pinning: None,
        arweave: None,
        confirmations: rustdrive_application::confirmations::Confirmations::default(),
        arweave_settings: rustdrive_application::publishing::ArweaveSettings::default(),
    };
    let ports = IpfsJobPorts {
        uow: s.services.uow.clone(),
        blobs: s.services.blobs.clone(),
        keys: s.services.keys.clone(),
        clock: s.services.clock.clone(),
        ids: s.services.ids.clone(),
        publishing: publishing.clone(),
    };
    let jobs = || {
        let mut registry = JobRegistry::new();
        let pin: Arc<dyn JobHandler> = Arc::new(PinJob::new(ports.clone()));
        let unpin: Arc<dyn JobHandler> = Arc::new(UnpinJob::new(ports.clone()));
        registry.register(pin, 1).unwrap();
        registry.register(unpin, 1).unwrap();
        registry
    };
    let mut alice = s.alice.clone();
    alice.permissions.insert(Permission::PinIpfs);
    request_pin(&s.services, &publishing, &alice, held.file)
        .await
        .unwrap();
    drain(s, jobs()).await;
    request_unpin(&s.services, &publishing, &alice, held.file)
        .await
        .unwrap();
    drain(s, jobs()).await;
    let unpinned = "SELECT count(*) FROM ipfs_pins WHERE state = 'unpinned'";
    assert_eq!(s.number(unpinned).await, 1);
    tick(&OrphanSweep::new(ports)).await;
    Outcome::Allow
}

async fn annotations(s: &Stack, held: &Held) -> Outcome {
    let comment = NewComment {
        node: held.file,
        body: "a remark".into(),
        anchor: None,
        parent: None,
    };
    let comment = create_comment(&s.services, &s.alice, comment)
        .await
        .unwrap();
    delete_comment(&s.services, &s.alice, held.file, comment.id)
        .await
        .unwrap();
    let annotation = CreateAnnotation {
        file: held.file,
        anchor: json!({ "type": "text_range", "start": 1, "end": 2 }),
        body: json!({ "note": "here" }),
    };
    let made = create_annotation(&s.services, &s.alice, annotation)
        .await
        .unwrap();
    let target = AnnotationRef {
        file: held.file,
        annotation: made.annotation.id,
    };
    delete_annotation(&s.services, &s.alice, target)
        .await
        .unwrap();
    Outcome::Allow
}

/// The events go; what the hold is stays in the audit log.
async fn event_purge(s: &Stack) -> Outcome {
    chain(&s.db).await;
    s.clock.advance(60 * DAY);
    let (uow, clock) = (s.services.uow.clone(), s.clock.clone());
    tick(&EventPurge::new(uow, clock, 30 * DAY)).await;
    assert_eq!(s.number("SELECT count(*) FROM events").await, 0);
    let placed = "SELECT count(*) FROM audit_log WHERE action = 'legal_hold.placed'";
    assert_eq!(s.number(placed).await, 1);
    Outcome::Allow
}

/// No use case deletes a user or a tenant. SQL that tries, as the API role, meets the triggers on
/// the held content, whatever it starts with.
async fn tenant_rows(s: &Stack, held: &Held) -> Outcome {
    let mut api = api_conn(&s.db).await;
    let (t, file) = (s.tenant(), held.file);
    for sql in [
        format!("DELETE FROM nodes WHERE tenant_id = '{t}'"),
        format!("DELETE FROM versions WHERE tenant_id = '{t}'"),
        format!("DELETE FROM nodes WHERE created_by = 'alice' AND id = '{file}'"),
        format!(
            "WITH gone AS (DELETE FROM drives WHERE tenant_id = '{t}')
             DELETE FROM nodes WHERE tenant_id = '{t}'"
        ),
        format!(
            "UPDATE tenant_keks SET state = 'destroyed', wrapped = NULL WHERE tenant_id = '{t}'"
        ),
    ] {
        assert_eq!(
            sqlstate(&mut api, &sql).await.as_deref(),
            Some("RD002"),
            "{sql}"
        );
    }
    let tenant = format!("DELETE FROM tenants WHERE id = '{t}'");
    assert!(sqlstate(&mut api, &tenant).await.is_some());
    Outcome::Unreachable
}

// --- thumbnails ---------------------------------------------------------------------------------

/// A purge drops the thumbnail of held content and nothing else; a later view makes it again.
async fn purged_thumbnails(s: &Stack, held: &Held) -> Outcome {
    let source = s.blobs_of(held.file).await[1];
    let picture = s.make_thumbnail(source).await;
    let operator = SubjectId::new("operator:cli");
    let report = purge_thumbnails(s.services.uow.as_ref(), s.tenant(), &operator, PURGE_BATCH);
    assert_eq!(report.await.unwrap().records, 1);
    assert_eq!(s.thumbnails().await, 0);
    assert!(!s.readable(picture).await);
    let purged = "SELECT count(*) FROM events WHERE kind = 'thumbnails.purged' AND audited";
    assert_eq!(s.number(purged).await, 1, "audited");
    let again = s.make_thumbnail(source).await;
    assert!(s.readable(again).await, "made again");
    Outcome::Allow
}

/// The source is shredded while its picture is being made: the job stores nothing, and the
/// picture's object goes from the store at once.
async fn uncommitted_thumbnail(s: &Stack) -> Outcome {
    let free = free_file(s, "free.txt").await;
    let source = s.blobs_of(free.id).await[0];
    let objects = s.store.keys().len();
    let services = s.services.clone();
    let (tenant, version) = (s.tenant(), free.current_version.unwrap());
    let meanwhile: Meanwhile = Box::new(move || {
        let manager = KeyManager::from_services(&services);
        Box::pin(async move {
            let target = ShredTarget::Blob { version };
            manager
                .shred(tenant, &SubjectId::new("keys"), target)
                .await
                .unwrap();
        })
    });
    let finished = s
        .run_thumbnail(source, Arc::new(DecodeThen { meanwhile }))
        .await;
    assert_eq!(finished, Finished::Succeeded);
    assert_eq!(s.picture_of(source).await, None, "nothing recorded");
    assert_eq!(
        s.store.keys().len(),
        objects,
        "the picture's object is gone"
    );
    Outcome::Allow
}

/// Insights are derived copies: a writer, an operator and a withdrawn consent end those of held
/// content too, audited, and the held file stays.
async fn purged_insights(s: &Stack, held: &Held) -> Outcome {
    let (services, tenant) = (&s.services, s.tenant());
    let document = s.make_insights(held.file).await;
    delete_insights(services, &s.alice, held.file)
        .await
        .unwrap();
    assert_no_insights(s, document, "request").await;

    let document = s.make_insights(held.file).await;
    let (uow, operator) = (services.uow.as_ref(), SubjectId::new("operator:cli"));
    let batch = rustdrive_application::usecases::ai::PURGE_BATCH;
    let purge = purge_insights(uow, tenant, &operator, PurgeCause::Operator, batch);
    assert_eq!(purge.await.unwrap().documents, 1);
    assert_no_insights(s, document, "operator").await;

    let document = s.make_insights(held.file).await;
    withdraw_consent(services, &s.ai_admin()).await.unwrap();
    s.sweep_insights().await;
    assert_no_insights(s, document, "withdrawn").await;
    Outcome::Allow
}

/// No record is left, `document` is unreadable, and the purge for `cause` is on record.
async fn assert_no_insights(s: &Stack, document: BlobId, cause: &str) {
    assert_eq!(s.insights().await, 0, "{cause}");
    assert!(!s.readable(document).await, "{cause}");
    assert!(s.insights_purged(cause).await > 0, "{cause}: audited");
}

/// The source is shredded while the gateway answers: the job stores nothing, and the object of
/// the document goes from the store at once.
async fn uncommitted_insights(s: &Stack) -> Outcome {
    let free = free_file(s, "free.txt").await;
    let objects = s.store.keys();
    s.ask_insights(free.id).await;
    let services = s.services.clone();
    let (tenant, version) = (s.tenant(), free.current_version.unwrap());
    let shred = async move {
        let manager = KeyManager::from_services(&services);
        let target = ShredTarget::Blob { version };
        let keys = SubjectId::new("keys");
        manager.shred(tenant, &keys, target).await.unwrap();
    };
    let finished = s
        .run_ai(Arc::new(SlowGateway::new(0, Box::pin(shred))))
        .await;
    assert_eq!(finished, [Finished::Succeeded]);
    assert_eq!(s.insights().await, 0, "nothing recorded");
    assert_eq!(s.store.keys(), objects, "the document's object is gone");
    Outcome::Allow
}

/// Below a confidential folder nobody may see insights any more, so they go; the held file does
/// not. A file that waits for the gateway and may not be sent any more is forgotten.
async fn ineligible_insights(s: &Stack, held: &Held) -> Outcome {
    let document = s.make_insights(held.file).await;
    let set = set_confidential(&s.services, &s.alice, held.folder, true);
    set.await.unwrap();
    s.sweep_insights().await;
    assert_no_insights(s, document, "no_eligible_file").await;

    let free = free_file(s, "free.txt").await;
    s.ask_insights(free.id).await;
    let down = Arc::new(FakeModelGateway::default());
    down.script(Err(GatewayError::Unreachable));
    s.run_ai(down).await;
    assert_eq!(s.insights().await, 1, "waits");
    trash_node(&s.services, &s.alice, free.id).await.unwrap();
    s.clock.advance(Duration::from_hours(1));
    s.sweep_insights().await;
    assert_eq!(s.insights().await, 0, "forgotten");
    Outcome::Allow
}

// --- jobs ---------------------------------------------------------------------------------------

async fn enqueue(s: &Stack, kind: &str, payload: serde_json::Value) {
    use rustdrive_application::ports::job_queue::NewJob;
    let job = NewJob {
        id: rustdrive_domain::JobId::from_uuid(s.services.ids.next()),
        tenant: s.tenant(),
        kind: kind.into(),
        payload,
        run_at: s.services.clock.now(),
        max_attempts: 1,
        dedup_key: None,
    };
    let mut tx = s.services.uow.begin().await.unwrap();
    tx.jobs().enqueue(&job).await.unwrap();
    tx.commit().await.unwrap();
}

/// Runs the registered kinds' jobs until none is due.
async fn drain(s: &Stack, registry: JobRegistry) {
    let runner = JobRunner::new(
        s.services.uow.clone(),
        s.services.clock.clone(),
        Arc::new(registry),
        WorkerSettings {
            worker_id: "w".into(),
            lease: Duration::from_secs(30),
            backoff: Backoff::default(),
        },
    );
    s.clock.advance(Duration::from_secs(1));
    while let Some(job) = runner.claim().await.unwrap() {
        let finished = runner.run_claimed(&job).await.unwrap();
        assert_eq!(finished, Finished::Succeeded, "{}", job.kind);
    }
}
