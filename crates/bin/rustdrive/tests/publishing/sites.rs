//! Site publishing on the real nodes (tasks 5.4, 5.5, 5.6, 5.9 and 7.2): a folder previewed
//! and published with its confirmation token, then built by `site.build`.
//!
//! - IPFS: the UnixFS directory is pinned on Kubo, the site's IPNS name resolves to its root
//!   CID, a custom domain gets its DNSLink record, `sites.ipns_republish` re-imports a key Kubo
//!   lost and republishes, and unpublishing points the name at the empty directory and removes
//!   the key.
//! - Arweave: the files and their path manifest go in one submission, the estimate is reserved
//!   and settled once arlocal mines, and arlocal serves `<manifest>/index.html`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Bytes;
use rustdrive_application::RequestContext;
use rustdrive_application::error::AppError;
use rustdrive_application::fakes::FakeWorld;
use rustdrive_application::jobs::JobHandler;
use rustdrive_application::ports::ArweavePort;
use rustdrive_application::ports::arweave::{
    DataItem, ItemPage, ItemQuery, ItemStatus, ManifestOptions, SiteItem, SiteSubmission,
    Submission,
};
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::publishing::Publishing;
use rustdrive_application::usecases::sites::build::{BuildJob, SiteBuildSettings, SiteJobPorts};
use rustdrive_application::usecases::sites::ipns::{self, IpnsRepublish, UnpublishJob};
use rustdrive_application::usecases::sites::list::SiteView;
use rustdrive_application::usecases::sites::publish::{PublishOutcome, PublishSite, publish_site};
use rustdrive_application::usecases::sites::unpublish::unpublish_site;
use rustdrive_application::usecases::tree::{CreateFolder, create_folder};
use rustdrive_application::usecases::upload::testing::{provision_keys, upload_bytes};
use rustdrive_domain::{
    ArweaveId, LedgerKind, NodeId, OrgId, Permission, Site, SiteState, SiteTarget, SubjectId,
    Winston,
};

use crate::nodes;

/// The empty UnixFS directory, CIDv1: where an unpublished site's name points.
const EMPTY_DIRECTORY: &str = "bafybeiczsscdsbs7ffqz55asqdf3smv6klcw3gofszvwlyarci47bgf354";

struct Publisher {
    world: FakeWorld,
    alice: RequestContext,
    publishing: Publishing,
    folder: NodeId,
    index: Vec<u8>,
}

impl Publisher {
    /// alice (granted `drive.site.publish`) with a three-file folder and credits.
    async fn new(publishing: impl FnOnce(&mut Publishing)) -> Self {
        let world = nodes::world();
        provision_keys(&world).await;
        let (_, root) = world.personal_drive("alice").await;
        let mut alice = world.ctx("alice");
        alice.permissions.insert(Permission::PublishSite);
        let folder = CreateFolder {
            parent: root.id,
            name: "handbook".into(),
        };
        let folder = create_folder(&world.services, &alice, folder)
            .await
            .unwrap();
        let index = format!("<h1>handbook {}</h1>", nodes::run_nonce()).into_bytes();
        let docs = CreateFolder {
            parent: folder.id,
            name: "docs".into(),
        };
        let docs = create_folder(&world.services, &alice, docs).await.unwrap();
        upload_bytes(&world, &alice, folder.id, "index.html", &index).await;
        upload_bytes(&world, &alice, folder.id, "style.css", b"body{margin:0}").await;
        upload_bytes(&world, &alice, docs.id, "guide.html", b"<p>guide</p>").await;
        let mut ports = world.publishing();
        ports.ipfs = None;
        ports.arweave = None;
        ports.arweave_settings.confirmations = 1;
        publishing(&mut ports);
        let org = OrgId::new(format!("org-{}", world.tenant()));
        let operator = SubjectId::new("operator:cli");
        let s = &world.services;
        let credits = Winston::new(1_000_000_000_000);
        let granted = rustdrive_application::usecases::credits::grant(
            &*s.uow, &*s.clock, &org, credits, &operator,
        );
        granted.await.unwrap();
        Self {
            world,
            alice,
            publishing: ports,
            folder: folder.id,
            index,
        }
    }

    fn request(&self, target: SiteTarget, slug: &str) -> PublishSite {
        PublishSite {
            folder: self.folder,
            target,
            slug: slug.to_owned(),
            custom_domain: None,
            spa_fallback: false,
            listings: false,
            csp: None,
            arns_name: None,
            confirmation_token: None,
        }
    }

    /// Previews `cmd`, then publishes it with the preview's token.
    async fn publish(&self, mut cmd: PublishSite) -> SiteView {
        let s = &self.world.services;
        let outcome = publish_site(s, &self.publishing, &self.alice, cmd.clone()).await;
        let PublishOutcome::Preview(preview) = outcome.unwrap() else {
            panic!("expected a preview");
        };
        assert_eq!(preview.file_count, 3);
        cmd.confirmation_token = Some(preview.token.token);
        let outcome = publish_site(s, &self.publishing, &self.alice, cmd).await;
        let PublishOutcome::Published(view) = outcome.unwrap() else {
            panic!("expected the site");
        };
        assert_eq!(view.site.state, SiteState::Building);
        *view
    }

    fn ports(&self) -> Arc<SiteJobPorts> {
        let s = &self.world.services;
        Arc::new(SiteJobPorts {
            uow: s.uow.clone(),
            blobs: s.blobs.clone(),
            keys: s.keys.clone(),
            kms: s.kms.clone(),
            clock: s.clock.clone(),
            ids: s.ids.clone(),
            publishing: self.publishing.clone(),
            settings: SiteBuildSettings {
                confirmations: 1,
                ..SiteBuildSettings::default()
            },
        })
    }

    fn handlers(&self) -> Vec<Arc<dyn JobHandler>> {
        let ports = self.ports();
        vec![
            Arc::new(BuildJob::new(ports.clone())),
            Arc::new(UnpublishJob::new(ports)),
        ]
    }

    async fn site(&self, site: &Site) -> Site {
        let mut tx = self.world.services.uow.begin().await.unwrap();
        let found = tx.sites().get(site.tenant, site.id).await.unwrap();
        tx.rollback().await.unwrap();
        found.unwrap()
    }

    async fn ledger(&self) -> Vec<LedgerKind> {
        let mut tx = self.world.services.uow.begin().await.unwrap();
        let first = PageRequest::first(100);
        let page = tx
            .credits()
            .ledger(self.world.tenant(), &first)
            .await
            .unwrap();
        let kinds = page.items.iter().map(|e| e.kind).collect();
        tx.rollback().await.unwrap();
        kinds
    }

    async fn balance(&self) -> Winston {
        let mut tx = self.world.services.uow.begin().await.unwrap();
        let balance = tx.credits().balance(self.world.tenant()).await.unwrap();
        tx.rollback().await.unwrap();
        balance
    }
}

/// The path an IPNS name resolves to on Kubo, past Kubo's resolution cache.
async fn resolve(url: &str, name: &str) -> String {
    let resolved = nodes::kubo_rpc(url, "name/resolve?nocache=true", name).await;
    resolved["Path"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn ipfs_kubo_site_resolves_its_ipns_name_republishes_and_unpublishes() {
    let Some(url) = nodes::kubo_url() else {
        eprintln!("RUSTDRIVE_KUBO_URL is not set: skipping");
        return;
    };
    let kubo = nodes::kubo(&url);
    let env = Publisher::new(|p| p.ipfs = Some(kubo.clone())).await;
    let mut cmd = env.request(SiteTarget::Ipfs, "handbook");
    cmd.custom_domain = Some("docs.example.org".into());
    let view = env.publish(cmd).await;
    let runner = nodes::runner(&env.world, env.handlers());
    nodes::run_due(&runner).await;

    let site = env.site(&view.site).await;
    assert_eq!(site.state, SiteState::Published);
    let root = site.ipfs_root_cid.clone().unwrap();
    let name = site.ipns_name.clone().unwrap();
    assert_eq!(resolve(&url, name.as_str()).await, format!("/ipfs/{root}"));
    let index = nodes::kubo_rpc_raw(&url, "cat", &format!("/ipfs/{root}/index.html")).await;
    assert_eq!(
        index, env.index,
        "the confirmed publish released the plaintext"
    );
    let record = rustdrive_application::usecases::sites::build::dnslink_record(&site);
    assert_eq!(
        record.unwrap(),
        format!("_dnslink.docs.example.org TXT \"dnslink=/ipns/{name}\"")
    );

    // Kubo lost the key (a replaced node): the republish singleton imports it again.
    let key = ipns::key_name(site.id);
    kubo.remove_key(&key).await.unwrap();
    let report = IpnsRepublish::new(env.ports())
        .republish_all()
        .await
        .unwrap();
    assert_eq!((report.reimported, report.failed), (1, 0), "{report:?}");
    assert!(report.republished >= 1);
    let keys = kubo.list_keys().await.unwrap();
    assert!(keys.iter().any(|k| k.name == key));
    assert_eq!(resolve(&url, name.as_str()).await, format!("/ipfs/{root}"));

    // Unpublish: the name points at the empty directory and the key is gone.
    let s = &env.world.services;
    unpublish_site(s, &env.alice, env.folder).await.unwrap();
    nodes::run_due(&runner).await;
    assert_eq!(
        resolve(&url, name.as_str()).await,
        format!("/ipfs/{EMPTY_DIRECTORY}")
    );
    let keys = kubo.list_keys().await.unwrap();
    assert!(!keys.iter().any(|k| k.name == key));
    let report = IpnsRepublish::new(env.ports())
        .republish_all()
        .await
        .unwrap();
    assert_eq!(
        report.republished, 0,
        "an unpublished site is not republished"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn arlocal_site_is_one_submission_settled_and_served_by_its_manifest() {
    let Some(url) = nodes::arlocal_url() else {
        eprintln!("RUSTDRIVE_ARLOCAL_URL is not set: skipping");
        return;
    };
    let counted = Arc::new(Counted::new(nodes::arweave(&url).await));
    let arweave: Arc<dyn ArweavePort> = counted.clone();
    let env = Publisher::new(|p| p.arweave = Some(arweave.clone())).await;
    let before = env.balance().await;
    let view = env
        .publish(env.request(SiteTarget::Arweave, "handbook"))
        .await;
    let reserved = before.get() - env.balance().await.get();
    assert!(reserved > 0, "the estimate is reserved at confirmation");

    let runner = nodes::runner(&env.world, env.handlers());
    let published = || async { env.site(&view.site).await.state == SiteState::Published };
    nodes::mine_until(&env.world, &runner, &url, published).await;

    assert_eq!(
        counted.submissions.load(Ordering::SeqCst),
        1,
        "one submission"
    );
    let site = env.site(&view.site).await;
    let manifest = site.arweave_manifest_id.clone().unwrap();
    assert_eq!(
        env.balance().await.get(),
        before.get() - reserved,
        "settled"
    );
    let ledger = env.ledger().await;
    assert!(ledger.contains(&LedgerKind::Settle));
    assert!(!ledger.contains(&LedgerKind::Refund));

    let index = served(&url, &manifest, "index.html").await;
    assert_eq!(index, env.index);
    let guide = served(&url, &manifest, "docs/guide.html").await;
    assert_eq!(guide, b"<p>guide</p>");
}

/// What arlocal serves at `<manifest>/<path>`, retried while it unbundles.
async fn served(url: &str, manifest: &ArweaveId, path: &str) -> Vec<u8> {
    for _ in 0..50 {
        let (status, body) = nodes::get(&format!("{url}/{manifest}/{path}")).await;
        if status == 200 {
            return body;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("arlocal never serves {manifest}/{path}");
}

/// The real adapter, counting submissions.
#[derive(Debug)]
struct Counted {
    inner: Arc<dyn ArweavePort>,
    submissions: AtomicU32,
}

impl Counted {
    fn new(inner: Arc<dyn ArweavePort>) -> Self {
        Self {
            inner,
            submissions: AtomicU32::new(0),
        }
    }
}

#[async_trait]
impl ArweavePort for Counted {
    async fn price(&self, bytes: u64) -> Result<Winston, AppError> {
        self.inner.price(bytes).await
    }

    async fn submit(&self, items: Vec<DataItem>) -> Result<Submission, AppError> {
        self.submissions.fetch_add(1, Ordering::SeqCst);
        self.inner.submit(items).await
    }

    async fn submit_site(
        &self,
        files: Vec<SiteItem>,
        manifest: ManifestOptions,
    ) -> Result<SiteSubmission, AppError> {
        self.submissions.fetch_add(1, Ordering::SeqCst);
        self.inner.submit_site(files, manifest).await
    }

    async fn status(&self, submission: &Submission) -> Result<ItemStatus, AppError> {
        self.inner.status(submission).await
    }

    async fn fetch_item(&self, id: &ArweaveId) -> Result<Bytes, AppError> {
        self.inner.fetch_item(id).await
    }

    async fn query(&self, query: &ItemQuery) -> Result<ItemPage, AppError> {
        self.inner.query(query).await
    }

    fn wallet_address(&self) -> Option<String> {
        self.inner.wallet_address()
    }
}
