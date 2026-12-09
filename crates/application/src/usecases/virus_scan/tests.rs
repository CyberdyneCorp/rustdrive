use std::sync::Mutex;

use rustdrive_domain::{JobId, NodeKind};

use super::*;
use crate::fakes::{EICAR, FakeVirusScan, FakeWorld};
use crate::ports::job_queue::JobState;
use crate::ports::page::PageRequest;
use crate::ports::tree_repo::ChildQuery;
use crate::ports::{Clock, IdGen};
use crate::usecases::download::{self, testing::seed_file};
use crate::usecases::tree::{self, CopyNode, CreateFolder, ListChildren};

/// Small segments, so a few KiB of content spans several of them.
const SEGMENT: u32 = 4096;

struct Setup {
    world: FakeWorld,
    folder: Node,
    file: Node,
}

/// A folder of alice's with one quarantined file holding `content`.
async fn quarantined(content: &[u8]) -> Setup {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let ctx = world.ctx("alice");
    let folder = tree::create_folder(
        &world.services,
        &ctx,
        CreateFolder {
            parent: root.id,
            name: "inbox".into(),
        },
    )
    .await
    .unwrap();
    let file = seed_file(&world, &folder, "upload.bin", &[content], SEGMENT)
        .await
        .node;
    let mut tx = world.uow.begin().await.unwrap();
    tx.tree().quarantine(world.tenant(), file.id).await.unwrap();
    tx.commit().await.unwrap();
    Setup {
        world,
        folder,
        file,
    }
}

fn handler(world: &FakeWorld, scanner: Arc<dyn VirusScanPort>) -> VirusScanJob {
    let s = &world.services;
    VirusScanJob::new(s.uow.clone(), s.blobs.clone(), s.keys.clone(), scanner)
}

fn job(world: &FakeWorld, payload: serde_json::Value) -> Job {
    let now = world.clock.now();
    Job {
        id: JobId::from_uuid(world.ids.next()),
        tenant: world.tenant(),
        kind: VIRUS_SCAN_KIND.into(),
        payload,
        state: JobState::Running,
        attempts: 1,
        max_attempts: 5,
        run_at: now,
        locked_by: Some("w".into()),
        locked_until: None,
        last_error: None,
        created_at: now,
        updated_at: now,
        traceparent: None,
    }
}

async fn run(setup: &Setup, scanner: Arc<dyn VirusScanPort>) -> Result<(), JobError> {
    let payload = json!({ "node": setup.file.id.to_string() });
    handler(&setup.world, scanner)
        .run(&job(&setup.world, payload))
        .await
}

async fn is_quarantined(setup: &Setup) -> bool {
    let state = setup.world.uow.state().await;
    state.tree.quarantined.contains(&setup.file.id)
}

/// The names alice sees in the folder.
async fn listed(setup: &Setup) -> Vec<String> {
    let cmd = ListChildren {
        parent: setup.folder.id,
        query: ChildQuery::default(),
        page: PageRequest::first(50),
    };
    let ctx = setup.world.ctx("alice");
    tree::list_children(&setup.world.services, &ctx, cmd)
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|v| v.node.name.to_string())
        .collect()
}

#[tokio::test]
async fn a_quarantined_file_is_invisible_to_every_read_path() {
    let setup = quarantined(b"%PDF-1.7 clean").await;
    let (world, ctx) = (&setup.world, setup.world.ctx("alice"));
    let s = &world.services;

    assert_eq!(listed(&setup).await, Vec::<String>::new());
    let err = tree::get_node(s, &ctx, setup.file.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let err = download::locate(s, &ctx, setup.file.id, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let copy = CopyNode {
        source: setup.folder.id,
        parent: None,
        name: Some("inbox copy".into()),
    };
    let copied = tree::copy_node(s, &ctx, copy).await.unwrap();
    let state = world.uow.state().await;
    assert!(
        state
            .tree
            .nodes
            .values()
            .all(|n| n.parent != Some(copied.node.id)),
        "a copy of the folder must not carry the unscanned file"
    );
}

#[tokio::test]
async fn a_clean_file_is_released_with_file_created() {
    let setup = quarantined(b"%PDF-1.7 clean").await;
    run(&setup, Arc::new(FakeVirusScan::default()))
        .await
        .unwrap();

    assert!(!is_quarantined(&setup).await);
    assert_eq!(listed(&setup).await, ["upload.bin"]);
    let events = setup.world.uow.events_of(EventKind::FileCreated).await;
    let created: Vec<_> = events
        .iter()
        .filter(|e| e.node == Some(setup.file.id))
        .collect();
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].payload["name"], "upload.bin");
    assert_eq!(created[0].payload["parent"], setup.folder.id.to_string());
    assert_eq!(
        setup
            .world
            .uow
            .events_of(EventKind::FileInfected)
            .await
            .len(),
        0
    );
}

#[tokio::test]
async fn an_infected_file_is_deleted_and_audited_without_ever_appearing() {
    let mut content = b"MZ".to_vec();
    content.extend_from_slice(EICAR.as_bytes());
    let setup = quarantined(&content).await;
    let blob =
        setup.world.uow.state().await.versions.versions[&setup.file.current_version.unwrap()].blob;
    run(&setup, Arc::new(FakeVirusScan::default()))
        .await
        .unwrap();

    let state = setup.world.uow.state().await;
    assert!(!state.tree.nodes.contains_key(&setup.file.id));
    assert!(!state.tree.quarantined.contains(&setup.file.id));
    assert!(
        state
            .versions
            .versions
            .values()
            .all(|v| v.node != setup.file.id)
    );
    assert_eq!(
        state.blobs.blobs[&blob].refcount, 0,
        "the blob reference is released"
    );
    assert_eq!(listed(&setup).await, Vec::<String>::new());
    let infected = setup.world.uow.events_of(EventKind::FileInfected).await;
    assert_eq!(infected.len(), 1);
    assert!(infected[0].audited);
    assert_eq!(infected[0].payload["signature"], "Eicar-Test-Signature");
    assert_eq!(infected[0].payload["name"], "upload.bin");
    let created = setup.world.uow.events_of(EventKind::FileCreated).await;
    assert!(created.iter().all(|e| e.node != Some(setup.file.id)));
}

/// A scanner that fails every scan with `code`, like a clamd that is down, times out or
/// refuses the size.
#[derive(Debug)]
struct Failing(ErrorCode);

#[async_trait]
impl VirusScanPort for Failing {
    async fn scan(&self, _content: ByteStream) -> Result<ScanVerdict, AppError> {
        Err(AppError::new(self.0, "the scan failed"))
    }
}

#[tokio::test]
async fn an_unavailable_or_timed_out_scanner_is_retried_and_the_file_stays_hidden() {
    let setup = quarantined(b"clean").await;
    let down = Arc::new(FakeVirusScan::default());
    down.set_unavailable(true);
    let err = run(&setup, down.clone()).await.unwrap_err();
    assert!(err.retryable, "{err:?}");
    // The clamd adapter reports its deadline as `unavailable` too.
    let err = run(&setup, Arc::new(Failing(ErrorCode::Unavailable)))
        .await
        .unwrap_err();
    assert!(err.retryable, "{err:?}");
    assert!(is_quarantined(&setup).await);
    assert_eq!(listed(&setup).await, Vec::<String>::new());

    down.set_unavailable(false);
    run(&setup, down).await.unwrap();
    assert_eq!(listed(&setup).await, ["upload.bin"]);
}

#[tokio::test]
async fn content_too_large_to_scan_stays_quarantined_and_is_dead_lettered() {
    let setup = quarantined(b"clean").await;
    let err = run(&setup, Arc::new(Failing(ErrorCode::PayloadTooLarge)))
        .await
        .unwrap_err();
    assert!(!err.retryable, "{err:?}");
    assert!(err.message.contains("stays quarantined"), "{err:?}");
    assert!(is_quarantined(&setup).await);
}

/// Records the chunks it is handed and answers clean.
#[derive(Debug, Default)]
struct Recording {
    chunks: Mutex<Vec<usize>>,
    content: Mutex<Vec<u8>>,
}

#[async_trait]
impl VirusScanPort for Recording {
    async fn scan(&self, mut content: ByteStream) -> Result<ScanVerdict, AppError> {
        while let Some(chunk) = content.next().await {
            let chunk = chunk?;
            self.chunks.lock().unwrap().push(chunk.len());
            self.content.lock().unwrap().extend_from_slice(&chunk);
        }
        Ok(ScanVerdict::Clean)
    }
}

#[tokio::test]
async fn the_scanner_gets_the_decrypted_content_one_segment_at_a_time() {
    let content: Vec<u8> = (0..5 * SEGMENT + 123).map(|i| (i % 251) as u8).collect();
    let setup = quarantined(&content).await;
    let recording = Arc::new(Recording::default());
    run(&setup, recording.clone()).await.unwrap();

    assert_eq!(*recording.content.lock().unwrap(), content);
    let chunks = recording.chunks.lock().unwrap();
    assert_eq!(chunks.len(), 6);
    assert!(
        chunks.iter().all(|len| *len <= SEGMENT as usize),
        "{chunks:?}"
    );
}

#[tokio::test]
async fn eicar_across_a_segment_boundary_is_found() {
    let mut content = vec![b' '; SEGMENT as usize - 10];
    content.extend_from_slice(EICAR.as_bytes());
    let setup = quarantined(&content).await;
    run(&setup, Arc::new(FakeVirusScan::default()))
        .await
        .unwrap();
    assert!(
        !setup
            .world
            .uow
            .state()
            .await
            .tree
            .nodes
            .contains_key(&setup.file.id)
    );
}

#[tokio::test]
async fn a_rerun_after_the_verdict_does_nothing() {
    let setup = quarantined(b"clean").await;
    let scanner = Arc::new(Recording::default());
    run(&setup, scanner.clone()).await.unwrap();
    run(&setup, scanner.clone()).await.unwrap();
    assert_eq!(scanner.chunks.lock().unwrap().len(), 1, "scanned once");
    let created = setup.world.uow.events_of(EventKind::FileCreated).await;
    assert_eq!(
        created
            .iter()
            .filter(|e| e.node == Some(setup.file.id))
            .count(),
        1
    );
}

#[tokio::test]
async fn a_node_that_was_never_quarantined_is_left_alone() {
    let setup = quarantined(b"clean").await;
    let mut tx = setup.world.uow.begin().await.unwrap();
    let tenant = setup.world.tenant();
    tx.tree()
        .release_quarantine(tenant, setup.file.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let scanner = Arc::new(Recording::default());
    run(&setup, scanner.clone()).await.unwrap();
    assert_eq!(scanner.chunks.lock().unwrap().len(), 0);
    // Another tenant's job naming this node finds nothing either.
    let mut other = job(&setup.world, json!({ "node": setup.file.id.to_string() }));
    other.tenant = setup.world.other_tenant();
    handler(&setup.world, scanner.clone())
        .run(&other)
        .await
        .unwrap();
    assert_eq!(scanner.chunks.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn a_payload_without_a_node_is_dead_lettered() {
    let world = FakeWorld::new();
    let scanner = Arc::new(FakeVirusScan::default());
    for payload in [json!({}), json!({ "node": "not-a-uuid" })] {
        let err = handler(&world, scanner.clone())
            .run(&job(&world, payload))
            .await
            .unwrap_err();
        assert!(!err.retryable, "{err:?}");
    }
}

#[tokio::test]
async fn one_scan_job_is_queued_per_node() {
    let setup = quarantined(b"clean").await;
    let world = &setup.world;
    assert_eq!(setup.file.kind, NodeKind::File);
    let mut tx = world.uow.begin().await.unwrap();
    let now = world.clock.now();
    let first = scan_job(JobId::from_uuid(world.ids.next()), &setup.file, now);
    let second = scan_job(JobId::from_uuid(world.ids.next()), &setup.file, now);
    let a = tx.jobs().enqueue(&first).await.unwrap();
    let b = tx.jobs().enqueue(&second).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(a, b);
    assert_eq!(first.kind, VIRUS_SCAN_KIND);
    assert_eq!(first.payload["node"], setup.file.id.to_string());
}

// --- the quarantine sweep ---

const HOUR: std::time::Duration = std::time::Duration::from_hours(1);

async fn sweep(world: &FakeWorld, max_age: std::time::Duration) {
    use crate::fakes::FakeSingletonLock;
    use crate::jobs::{SingletonRunner, Step};
    let task = QuarantineSweep::new(world.uow.clone(), world.clock.clone(), max_age).with_batch(1);
    let mut runner = SingletonRunner::new(Arc::new(FakeSingletonLock::default()), Arc::new(task));
    assert_eq!(runner.step().await.unwrap(), Step::Ran);
}

/// Another quarantined file in the setup's folder.
async fn quarantine_another(setup: &Setup, name: &str) -> Node {
    let world = &setup.world;
    let file = seed_file(world, &setup.folder, name, &[b"more"], SEGMENT)
        .await
        .node;
    let mut tx = world.uow.begin().await.unwrap();
    tx.tree().quarantine(world.tenant(), file.id).await.unwrap();
    tx.commit().await.unwrap();
    file
}

#[tokio::test]
async fn uploads_quarantined_too_long_are_deleted_and_audited() {
    let setup = quarantined(b"clean").await;
    let world = &setup.world;
    let second = quarantine_another(&setup, "second.bin").await;
    let blob = world.uow.state().await.versions.versions[&setup.file.current_version.unwrap()].blob;
    // The dead-lettered upload keeps its name taken.
    let ctx = world.ctx("alice");
    let again = CreateFolder {
        parent: setup.folder.id,
        name: "upload.bin".into(),
    };
    let err = tree::create_folder(&world.services, &ctx, again.clone())
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NameConflict);

    world.clock.set(world.clock.now() + 73 * HOUR);
    sweep(world, 72 * HOUR).await;

    let state = world.uow.state().await;
    for file in [&setup.file, &second] {
        assert!(!state.tree.nodes.contains_key(&file.id));
        assert!(!state.tree.quarantined.contains(&file.id));
    }
    assert_eq!(
        state.blobs.blobs[&blob].refcount, 0,
        "blob reference released"
    );
    drop(state);
    let expired = world.uow.events_of(EventKind::FileQuarantineExpired).await;
    assert_eq!(expired.len(), 2);
    assert!(expired.iter().all(|e| e.audited && e.actor.is_none()));
    let first = expired
        .iter()
        .find(|e| e.node == Some(setup.file.id))
        .unwrap();
    assert_eq!(first.payload["name"], "upload.bin");
    assert_eq!(first.payload["uploaded_by"], setup.file.created_by.as_str());
    tree::create_folder(&world.services, &ctx, again)
        .await
        .unwrap();
}

#[tokio::test]
async fn the_sweep_spares_young_and_released_uploads() {
    let setup = quarantined(b"clean").await;
    let world = &setup.world;
    run(&setup, Arc::new(FakeVirusScan::default()))
        .await
        .unwrap();
    world.clock.set(world.clock.now() + 71 * HOUR);
    let young = quarantine_another(&setup, "young.bin").await;
    world.clock.set(world.clock.now() + 2 * HOUR);
    sweep(world, 72 * HOUR).await;

    let state = world.uow.state().await;
    assert!(state.tree.nodes.contains_key(&setup.file.id), "released");
    assert!(state.tree.quarantined.contains(&young.id), "still young");
    drop(state);
    let expired = world.uow.events_of(EventKind::FileQuarantineExpired).await;
    assert_eq!(expired.len(), 0);
}

/// Regression: the tree hides a quarantined node from the subtree walk, so deleting one must
/// name its `parent` relationship itself, or the graph keeps a tuple of a deleted file.
#[tokio::test]
async fn deleting_a_quarantined_file_deletes_its_parent_relationship() {
    use crate::outbox::tuples::parent_of;
    use rustdrive_domain::RelationshipOp;

    let mut content = b"MZ".to_vec();
    content.extend_from_slice(EICAR.as_bytes());
    let setup = quarantined(&content).await;
    run(&setup, Arc::new(FakeVirusScan::default()))
        .await
        .unwrap();

    let expected = RelationshipOp::Delete(parent_of(&setup.file).unwrap());
    let state = setup.world.uow.state().await;
    let deletes = state
        .outbox
        .entries
        .values()
        .flat_map(|e| e.batch.ops().to_vec())
        .filter(|op| *op == expected)
        .count();
    assert_eq!(deletes, 1, "one delete of the file's parent tuple");
}
