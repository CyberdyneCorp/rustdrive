//! Tests of the site jobs on the fakes (W2-SITES-BUILD): `site.build` for IPFS and Arweave,
//! `site.unpublish` and `sites.ipns_republish`. A site and its snapshot are seeded as the
//! confirmed publish leaves them: `building`, with the snapshot current.

mod arweave;
mod ipfs;
mod republish;

use std::sync::Arc;

use rustdrive_domain::{
    CreditRef, CreditRefKind, DepthLimit, EventKind, JobId, NewNode, Node, NodeId, NodeKind,
    NodeName, Site, SiteId, SitePath, SiteSlug, SiteSnapshot, SiteState, SiteTarget, SnapshotFile,
    SnapshotId, SubjectId, Winston,
};
use serde_json::{Value, json};

use super::{BuildJob, PollDecision, SiteBuildSettings, SiteJobPorts, decide};
use crate::fakes::{Before, FakeWorld, HookedIpfs};
use crate::jobs::{JobError, JobHandler};
use crate::ports::job_queue::{Job, JobState};
use crate::ports::{BlobStore, Clock, IdGen};
use crate::uow::UnitOfWork;
use crate::usecases::sites::ipns::{IpnsRepublish, UnpublishJob};
use crate::usecases::upload::testing::{provision_keys, upload_bytes};

/// The publisher of every seeded site.
const PUBLISHER: &str = "alice";
/// The files of a three-file site.
const FILES: [(&str, &[u8]); 3] = [
    ("index.html", b"<h1>Handbook</h1>"),
    ("style.css", b"body { margin: 0 }"),
    ("docs/guide.html", b"<p>Guide</p>"),
];

#[derive(Clone)]
struct Env {
    world: FakeWorld,
    root: Node,
    ports: Arc<SiteJobPorts>,
}

impl Env {
    async fn new() -> Self {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive(PUBLISHER).await;
        provision_keys(&world).await;
        let ports = Arc::new(ports(&world));
        Self { world, root, ports }
    }

    /// With IPFS and Arweave off on this worker.
    async fn without_publishing() -> Self {
        let mut env = Self::new().await;
        let mut ports = ports(&env.world);
        ports.publishing.ipfs = None;
        ports.publishing.arweave = None;
        env.ports = Arc::new(ports);
        env
    }

    /// Routes this env's IPFS calls through a [`HookedIpfs`] that runs `step` once,
    /// just before the first `op`.
    fn hook_ipfs(
        &mut self,
        op: Before,
        step: impl std::future::Future<Output = ()> + Send + 'static,
    ) {
        let hooked = HookedIpfs::new(self.world.ipfs.clone(), op, step);
        let mut ports = ports(&self.world);
        ports.publishing.ipfs = Some(Arc::new(hooked));
        self.ports = Arc::new(ports);
    }

    /// Flips a bit in the last byte (an AEAD tag) of the stored ciphertext of `site`'s
    /// snapshot file `path`.
    async fn corrupt(&self, site: &Site, path: &str) {
        let tenant = self.world.tenant();
        let path = SitePath::from_request(path).unwrap();
        let mut tx = self.world.uow.begin().await.unwrap();
        let snapshot = site.current_snapshot.unwrap();
        let file = tx.site_snapshots().file(tenant, snapshot, &path).await;
        let blob = tx.blobs().get(tenant, file.unwrap().unwrap().blob).await;
        tx.rollback().await.unwrap();
        let key = blob.unwrap().unwrap().object_key;
        let mut bytes = self.world.blobs.object(&key).unwrap().to_vec();
        *bytes.last_mut().unwrap() ^= 0x01;
        let len = bytes.len() as u64;
        let body = Box::pin(futures::stream::iter([Ok(bytes::Bytes::from(bytes))]));
        self.world.blobs.put(&key, body, len).await.unwrap();
    }

    /// Seeds `files` and a `building` site of `target` whose current snapshot lists them.
    async fn site(&self, target: SiteTarget, slug: &str, files: &[(&str, &[u8])]) -> Site {
        let id = SiteId::from_uuid(self.world.ids.next());
        let snapshot = self.snapshot(id, files).await;
        let folder = self.folder(slug).await;
        let site = Site {
            id,
            tenant: self.world.tenant(),
            folder: folder.id,
            slug: SiteSlug::parse(slug, &[]).unwrap(),
            target,
            state: SiteState::Building,
            current_snapshot: Some(snapshot),
            spa_fallback: false,
            listings: false,
            csp: None,
            custom_domain: None,
            sealed_ipns_key: None,
            ipns_kek_version: None,
            ipns_name: None,
            ipfs_root_cid: None,
            arweave_manifest_id: None,
            arns_name: None,
            published_by: SubjectId::new(PUBLISHER),
            published_at: self.world.clock.now(),
            unpublished_at: None,
        };
        let mut tx = self.world.uow.begin().await.unwrap();
        tx.sites().insert(&site).await.unwrap();
        tx.commit().await.unwrap();
        site
    }

    /// A folder of the root: each site publishes its own.
    async fn folder(&self, name: &str) -> Node {
        let new = NewNode {
            id: NodeId::from_uuid(self.world.ids.next()),
            kind: NodeKind::Folder,
            name: NodeName::parse(name).unwrap(),
            created_by: SubjectId::new(PUBLISHER),
            at: self.world.clock.now(),
        };
        let folder = Node::child_of(&self.root, new, DepthLimit::DEFAULT).unwrap();
        let mut tx = self.world.uow.begin().await.unwrap();
        tx.tree().insert(&folder).await.unwrap();
        tx.commit().await.unwrap();
        folder
    }

    /// A snapshot of site `site` with `files`, each uploaded as a file of the root.
    async fn snapshot(&self, site: SiteId, files: &[(&str, &[u8])]) -> SnapshotId {
        let tenant = self.world.tenant();
        let id = SnapshotId::from_uuid(self.world.ids.next());
        let mut rows = Vec::new();
        for (path, content) in files {
            let name = format!("{id}-{}", path.replace('/', "-"));
            let ctx = self.world.ctx(PUBLISHER);
            let uploaded = upload_bytes(&self.world, &ctx, self.root.id, &name, content).await;
            let version = &uploaded.version;
            rows.push(SnapshotFile {
                tenant,
                snapshot: id,
                path: SitePath::from_request(path).unwrap(),
                node: uploaded.node.id,
                version: version.id,
                blob: version.blob,
                size: version.size,
                mime_type: mime(path).into(),
            });
        }
        let snapshot = SiteSnapshot {
            id,
            tenant,
            site,
            file_count: u32::try_from(rows.len()).unwrap(),
            total_bytes: rows.iter().map(|r| r.size).sum(),
            created_by: SubjectId::new(PUBLISHER),
            created_at: self.world.clock.now(),
        };
        let mut tx = self.world.uow.begin().await.unwrap();
        tx.site_snapshots().insert(&snapshot, &rows).await.unwrap();
        tx.commit().await.unwrap();
        id
    }

    /// Takes a new snapshot of `files` for `site`, as a republish does: `building` again.
    async fn republish(&self, site: &Site, files: &[(&str, &[u8])]) -> Site {
        let snapshot = self.snapshot(site.id, files).await;
        let mut site = self.site_row(site.id).await;
        site.current_snapshot = Some(snapshot);
        site.state = SiteState::Building;
        self.save(&site).await;
        site
    }

    async fn save(&self, site: &Site) {
        let mut tx = self.world.uow.begin().await.unwrap();
        assert!(tx.sites().update(site).await.unwrap());
        tx.commit().await.unwrap();
    }

    async fn site_row(&self, id: SiteId) -> Site {
        let mut tx = self.world.uow.begin().await.unwrap();
        let site = tx.sites().get(self.world.tenant(), id).await.unwrap();
        tx.rollback().await.unwrap();
        site.unwrap()
    }

    /// Marks `site` unpublished, as the unpublish use case does.
    async fn unpublish(&self, site: &Site) -> Site {
        let mut site = self.site_row(site.id).await;
        site.state = SiteState::Unpublished;
        site.unpublished_at = Some(self.world.clock.now());
        self.save(&site).await;
        site
    }

    fn builder(&self) -> BuildJob {
        BuildJob::new(self.ports.clone())
    }

    fn unpublisher(&self) -> UnpublishJob {
        UnpublishJob::new(self.ports.clone())
    }

    fn republisher(&self) -> IpnsRepublish {
        IpnsRepublish::new(self.ports.clone())
    }

    fn job(&self, kind: &str, payload: Value) -> Job {
        let now = self.world.clock.now();
        Job {
            id: JobId::from_uuid(self.world.ids.next()),
            tenant: self.world.tenant(),
            kind: kind.to_owned(),
            payload,
            state: JobState::Running,
            attempts: 1,
            max_attempts: u32::MAX,
            run_at: now,
            locked_by: Some("test".into()),
            locked_until: None,
            last_error: None,
            created_at: now,
            updated_at: now,
            traceparent: None,
        }
    }

    /// Runs the `site.build` job of `site`'s current snapshot.
    async fn build(&self, site: &Site) -> Result<(), JobError> {
        let payload = json!({
            "site": site.id.to_string(),
            "snapshot": site.current_snapshot.unwrap().to_string(),
        });
        self.builder().run(&self.job(super::KIND, payload)).await
    }

    async fn run_unpublish(&self, site: &Site) -> Result<(), JobError> {
        let payload = json!({ "site": site.id.to_string() });
        self.unpublisher()
            .run(&self.job(super::super::ipns::UNPUBLISH_KIND, payload))
            .await
    }

    /// The queued `site.build` jobs, by due time.
    async fn queued_builds(&self) -> Vec<Job> {
        let state = self.world.uow.shared_state();
        let state = state.lock().await;
        let mut jobs: Vec<Job> = state
            .jobs
            .jobs
            .values()
            .filter(|j| j.kind == super::KIND && j.state == JobState::Queued)
            .cloned()
            .collect();
        jobs.sort_by_key(|j| (j.run_at, j.id));
        jobs
    }

    /// Runs the queued `site.build` jobs once each, marking those that succeed done.
    async fn run_queued_builds(&self) {
        for job in self.queued_builds().await {
            self.builder().run(&job).await.unwrap();
            let state = self.world.uow.shared_state();
            let mut state = state.lock().await;
            state.jobs.jobs.get_mut(&job.id).unwrap().state = JobState::Succeeded;
        }
    }

    /// Gives the tenant `winston` and reserves `cost` for `site`'s snapshot, as the confirmed
    /// Arweave publish does.
    async fn reserve(&self, site: &Site, winston: u64, cost: u64) {
        let tenant = self.world.tenant();
        let now = self.world.clock.now();
        let actor = SubjectId::new(PUBLISHER);
        let mut tx = self.world.uow.begin().await.unwrap();
        let credits = tx.credits();
        credits
            .grant(tenant, Winston::new(winston), &actor, now)
            .await
            .unwrap();
        let reference = snapshot_ref(site);
        credits
            .reserve(tenant, Winston::new(cost), reference, Some(&actor), now)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    async fn balance(&self) -> Winston {
        let mut tx = self.world.uow.begin().await.unwrap();
        let balance = tx.credits().balance(self.world.tenant()).await.unwrap();
        tx.rollback().await.unwrap();
        balance
    }

    async fn events(&self, kind: EventKind) -> Vec<rustdrive_domain::Event> {
        self.world.uow.events_of(kind).await
    }
}

fn ports(world: &FakeWorld) -> SiteJobPorts {
    let s = &world.services;
    SiteJobPorts {
        uow: s.uow.clone(),
        blobs: s.blobs.clone(),
        keys: s.keys.clone(),
        kms: s.kms.clone(),
        clock: s.clock.clone(),
        ids: s.ids.clone(),
        publishing: world.publishing(),
        settings: SiteBuildSettings {
            confirmations: 1,
            ..SiteBuildSettings::default()
        },
    }
}

fn snapshot_ref(site: &Site) -> CreditRef {
    CreditRef {
        kind: CreditRefKind::Site,
        id: site.current_snapshot.unwrap().as_uuid(),
    }
}

fn mime(path: &str) -> &'static str {
    match path.rsplit('.').next() {
        Some("html") => "text/html",
        Some("css") => "text/css",
        _ => "application/octet-stream",
    }
}

#[test]
fn polls_wait_for_the_threshold_and_fail_only_unmined_items_past_the_window() {
    use crate::ports::arweave::ItemStatus;
    let settings = SiteBuildSettings {
        confirmations: 3,
        ..SiteBuildSettings::default()
    };
    let at = time::OffsetDateTime::UNIX_EPOCH;
    let late = at + settings.confirm_window;
    let mined = |n| ItemStatus::Confirmed { confirmations: n };
    assert_eq!(
        decide(&mined(3), at, at, &settings),
        PollDecision::Confirmed
    );
    assert_eq!(decide(&mined(2), at, late, &settings), PollDecision::Wait);
    assert_eq!(
        decide(&ItemStatus::Pending, at, at, &settings),
        PollDecision::Wait
    );
    assert_eq!(
        decide(&ItemStatus::Pending, at, late, &settings),
        PollDecision::Failed
    );
    assert_eq!(
        decide(&ItemStatus::NotFound, at, late, &settings),
        PollDecision::Failed
    );
}

#[tokio::test]
async fn a_malformed_payload_is_a_permanent_failure() {
    let env = Env::new().await;
    for payload in [
        json!({}),
        json!({ "site": "x", "snapshot": "y" }),
        json!({ "site": SiteId::from_uuid(env.world.ids.next()).to_string(),
                "snapshot": SnapshotId::from_uuid(env.world.ids.next()).to_string(),
                "poll": { "manifest": "nope" } }),
    ] {
        let err = env
            .builder()
            .run(&env.job(super::KIND, payload))
            .await
            .unwrap_err();
        assert!(!err.retryable, "{err}");
    }
    let err = env
        .unpublisher()
        .run(&env.job(super::super::ipns::UNPUBLISH_KIND, json!({})))
        .await
        .unwrap_err();
    assert!(!err.retryable);
}

#[tokio::test]
async fn a_rustdrive_site_has_nothing_to_build() {
    let env = Env::new().await;
    let site = env.site(SiteTarget::Rustdrive, "plain", &FILES).await;
    env.build(&site).await.unwrap();
    assert_eq!(env.site_row(site.id).await, site);
}
