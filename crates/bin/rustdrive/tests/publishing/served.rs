//! The served gate (tasks 7.1 to 7.3 and 7.5 end to end): `serve --role api,worker` and
//! `serve --role sites` against Postgres, RustFS, Kubo and arlocal, configured as an operator
//! would (`ipfs.mode = "sidecar"`, `arweave.mode = "direct"` with the installation wallet,
//! `sites.domain = "sites.localhost"`), driven over the public API and the admin CLI:
//!
//! - a pinned file's CID is served by Kubo with the ciphertext only;
//! - full and anchor-only archives are confirmed on arlocal after mining;
//! - checkpoint anchoring confirms an anchor, `admin audit verify --anchors` passes (also with
//!   the local anchor rows deleted), exits 3 when the gateway is down and 1 naming the
//!   sequence of a rewritten checkpoint;
//! - a Rustdrive site is served at `<slug>.sites.localhost` without cookies and answers 404
//!   within 60 s of its unpublish; an IPFS site's name resolves to its root; an Arweave site is
//!   served by arlocal at `<manifest>/index.html`.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (and `psql`), `RUSTDRIVE_CONFORMANCE_ENDPOINT`,
//! `RUSTDRIVE_KUBO_URL` and `RUSTDRIVE_ARLOCAL_URL`; skipped while any is unset.

use std::future::Future;
use std::net::{SocketAddr, TcpListener};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use rustdrive_client::types::PageQuery;
use rustdrive_client::types::anchoring::{AnchorState, PutAnchoring};
use rustdrive_client::types::drives::DriveKind;
use rustdrive_client::types::files::{CreateFileRequest, CreateKind};
use rustdrive_client::types::sites::{PublishSiteRequest, Site, SiteState, SiteTarget};
use rustdrive_client::types::storage::{ArchiveMode, ArchiveRequest, ArchiveState, PinState};
use rustdrive_client::{ArchiveOutcome, Client, PublishOutcome, UploadTarget};
use uuid::Uuid;

use crate::nodes;
use crate::support::issuer::TestIssuer;
use crate::support::node::{Cluster, Node, TestDatabase};

const ORG: &str = "org-publishing-gate";
const WAIT: Duration = Duration::from_secs(240);
const INDEX: &str = "<h1>handbook</h1>";
const SECRET: &str = "board minutes, confidential: the merger closes on 3 March";

struct Services {
    database: String,
    s3: String,
    kubo: String,
    arlocal: String,
}

fn services() -> Option<Services> {
    let var = |name| std::env::var(name).ok();
    let services = Services {
        database: var("RUSTDRIVE_TEST_DATABASE_URL")?,
        s3: var("RUSTDRIVE_CONFORMANCE_ENDPOINT")?,
        kubo: nodes::kubo_url()?,
        arlocal: nodes::arlocal_url()?,
    };
    Some(services)
}

struct Gate {
    cluster: Cluster,
    api: Node,
    sites: Node,
    admin: Client,
    services: Services,
    _dir: tempfile::TempDir,
}

impl Gate {
    async fn start(services: Services) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
        let database = TestDatabase::new(&services.database);
        let mut cluster = Cluster::new(database, &services.s3, &issuer.url, dir.path()).await;
        let wallet = nodes::wallet();
        let wallet_file = dir.path().join("wallet.json");
        std::fs::write(&wallet_file, nodes::TEST_WALLET).unwrap();
        let mint = format!(
            "{}/mint/{}/1000000000000000",
            services.arlocal,
            wallet.address()
        );
        assert_eq!(nodes::get(&mint).await.0, 200, "arlocal mints");
        for (key, value) in [
            ("RUSTDRIVE_IPFS__MODE", "sidecar"),
            ("RUSTDRIVE_IPFS__RPC_URL", &services.kubo),
            ("RUSTDRIVE_ARWEAVE__MODE", "direct"),
            ("RUSTDRIVE_ARWEAVE__GATEWAY_URL", &services.arlocal),
            (
                "RUSTDRIVE_ARWEAVE__WALLET_FILE",
                wallet_file.to_str().unwrap(),
            ),
            ("RUSTDRIVE_ARWEAVE__WALLET_ADDRESS", wallet.address()),
            ("RUSTDRIVE_ARWEAVE__CONFIRMATIONS", "1"),
            ("RUSTDRIVE_ARWEAVE__POLL_INTERVAL_SECONDS", "1"),
            // arlocal listens on loopback over plain HTTP (decision C9).
            ("RUSTDRIVE_EGRESS__ALLOW_PRIVATE_TARGETS", "true"),
            ("RUSTDRIVE_EGRESS__ALLOW_HTTP", "true"),
            ("RUSTDRIVE_SITES__DOMAIN", "sites.localhost"),
            ("RUSTDRIVE_SITES__CACHE_SECONDS", "5"),
            ("RUSTDRIVE_AUDIT__CHECKPOINT_EVERY_ENTRIES", "1"),
            ("RUSTDRIVE_JOBS__POLL_INTERVAL_MS", "200"),
        ] {
            cluster.set(key, value);
        }
        let api = cluster.start("api,worker").await;
        let sites = cluster.start_sites().await;
        let token = issuer.admin_token("root", ORG, Duration::from_secs(3600));
        let admin = Client::new(&api.url()).unwrap().with_token(token);
        Self {
            cluster,
            api,
            sites,
            admin,
            services,
            _dir: dir,
        }
    }

    async fn root(&self) -> Uuid {
        let drives = self.admin.list_drives(&PageQuery::default()).await.unwrap();
        let personal = drives.drives.iter().find(|d| d.kind == DriveKind::Personal);
        personal.expect("a personal drive").root_id
    }

    async fn folder(&self, parent: Uuid, name: &str) -> Uuid {
        let request = CreateFileRequest {
            name: name.into(),
            parent_id: parent,
            kind: CreateKind::Folder,
            shortcut_target_id: None,
            description: None,
        };
        self.admin.create_file(&request, None).await.unwrap().id
    }

    async fn upload(&self, parent: Uuid, name: &str, mime: &str, body: &'static str) -> Uuid {
        let target = UploadTarget::NewFile {
            parent_id: parent,
            name: name.into(),
        };
        self.admin
            .upload_file(&target, mime, body)
            .await
            .unwrap()
            .id
    }

    /// A folder holding `index.html` and the secret minutes.
    async fn site_folder(&self, name: &str) -> (Uuid, Uuid) {
        let folder = self.folder(self.root().await, name).await;
        self.upload(folder, "index.html", "text/html", INDEX).await;
        let secret = self
            .upload(folder, "minutes.txt", "text/plain", SECRET)
            .await;
        (folder, secret)
    }

    fn cli(&self, args: &[&str]) -> Output {
        self.cluster.run(args)
    }

    fn psql(&self, sql: &str) -> String {
        let out = Command::new("psql")
            .arg(self.cluster.database_url())
            .args(["-v", "ON_ERROR_STOP=1", "-tAc", sql])
            .output()
            .expect("psql is needed");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// Mines a block, then asks `check` again, until it answers.
    async fn mined<T, F, Fut>(&self, what: &str, mut check: F) -> T
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Option<T>>,
    {
        let start = Instant::now();
        loop {
            if let Some(done) = check().await {
                return done;
            }
            assert!(start.elapsed() < WAIT, "{what} within {WAIT:?}");
            nodes::mine(&self.services.arlocal).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    async fn publish(&self, folder: Uuid, target: SiteTarget, slug: &str) -> Site {
        let mut request = PublishSiteRequest {
            target,
            slug: slug.into(),
            custom_domain: None,
            spa_fallback: false,
            listings: false,
            csp: None,
            arns_name: None,
            confirmation_token: None,
        };
        let preview = self.admin.publish_site(folder, &request).await.unwrap();
        let PublishOutcome::Preview(preview) = preview else {
            panic!("expected a preview");
        };
        assert_eq!(preview.file_count, 2);
        request.confirmation_token = Some(preview.confirmation_token);
        match self.admin.publish_site(folder, &request).await.unwrap() {
            PublishOutcome::Published(site) => site,
            PublishOutcome::Preview(_) => panic!("expected the site"),
        }
    }

    async fn published(&self, folder: Uuid) -> Site {
        self.mined("the site is published", || async {
            let site = self.admin.get_folder_site(folder).await.unwrap();
            assert_ne!(site.state, SiteState::Failed, "{site:?}");
            (site.state == SiteState::Published).then_some(site)
        })
        .await
    }

    /// A client of the `sites` node that resolves `<slug>.sites.localhost` to it.
    fn site_client(&self, slug: &str) -> (reqwest::Client, String) {
        let host = format!("{slug}.sites.localhost");
        let addr = SocketAddr::from(([127, 0, 0, 1], self.sites.port));
        let client = reqwest::Client::builder()
            .resolve(&host, addr)
            .build()
            .unwrap();
        (client, format!("http://{host}:{}", self.sites.port))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn served_publishing_gate() {
    let Some(services) = services() else {
        eprintln!("the database, S3, Kubo or arlocal variables are unset: skipping");
        return;
    };
    let mut gate = Gate::start(services).await;
    gate.admin.list_drives(&PageQuery::default()).await.unwrap();
    let granted = gate.cli(&[
        "admin",
        "credits",
        "grant",
        "--tenant",
        ORG,
        "--winston",
        "1000000000000",
    ]);
    assert!(
        granted.status.success(),
        "{}",
        String::from_utf8_lossy(&granted.stderr)
    );

    pins_carry_ciphertext(&gate).await;
    archives_confirm(&gate).await;
    anchors_verify(&mut gate).await;
    rustdrive_site_serves_then_unpublishes(&gate).await;
    ipfs_site_resolves(&gate).await;
    arweave_site_is_served_by_its_manifest(&gate).await;
    drop(gate.api);
    drop(gate.sites);
}

async fn pins_carry_ciphertext(gate: &Gate) {
    let (_, secret) = gate.site_folder("pinned").await;
    gate.admin.pin_file(secret).await.unwrap();
    let cid = gate
        .mined("the pin", || async {
            let storage = gate.admin.get_file_storage(secret).await.unwrap();
            let pin = storage.ipfs.first()?;
            assert_ne!(pin.state, PinState::Failed, "{pin:?}");
            (pin.state == PinState::Pinned).then(|| pin.cid.clone().unwrap())
        })
        .await;
    let served = nodes::kubo_rpc_raw(&gate.services.kubo, "cat", &cid).await;
    assert!(
        !nodes::leaks(&served, SECRET.as_bytes()),
        "no plaintext on IPFS"
    );
    if let Some(cli) = nodes::kubo_cli() {
        assert_eq!(nodes::cli_cid(&cli, &served), cid, "CIDs match Kubo");
    }
}

async fn archives_confirm(gate: &Gate) {
    let (_, secret) = gate.site_folder("archived").await;
    for mode in [ArchiveMode::Full, ArchiveMode::Anchor] {
        let mut request = ArchiveRequest {
            mode,
            confirmation_token: None,
        };
        let ArchiveOutcome::Estimate(estimate) =
            gate.admin.archive_file(secret, &request).await.unwrap()
        else {
            panic!("expected an estimate");
        };
        request.confirmation_token = Some(estimate.confirmation_token);
        let started = gate.admin.archive_file(secret, &request).await.unwrap();
        assert!(
            matches!(started, ArchiveOutcome::Accepted(_)),
            "{started:?}"
        );
    }
    let archives = gate
        .mined("both archives are confirmed", || async {
            let storage = gate.admin.get_file_storage(secret).await.unwrap();
            let states: Vec<_> = storage.arweave.iter().map(|a| a.state).collect();
            assert!(!states.contains(&ArchiveState::Failed), "{storage:?}");
            let done = states == [ArchiveState::Confirmed, ArchiveState::Confirmed];
            done.then_some(storage.arweave)
        })
        .await;
    for archive in archives {
        let id = archive.item_id.unwrap();
        let (status, body) = nodes::get(&format!("{}/{id}", gate.services.arlocal)).await;
        assert_eq!(status, 200);
        assert!(
            !nodes::leaks(&body, SECRET.as_bytes()),
            "{:?}",
            archive.mode
        );
    }
}

async fn anchors_verify(gate: &mut Gate) {
    let settings = PutAnchoring {
        enabled: true,
        interval_minutes: 15,
    };
    gate.admin.put_audit_anchoring(&settings).await.unwrap();
    let seq = gate
        .mined("a confirmed checkpoint anchor", || async {
            let anchoring = gate.admin.get_audit_anchoring(&PageQuery::default()).await;
            let anchor = anchoring.unwrap().anchors.into_iter().next()?;
            (anchor.state == AnchorState::Confirmed).then_some(anchor.checkpoint_seq)
        })
        .await;
    let verify = ["admin", "audit", "verify", "--tenant", ORG, "--anchors"];
    let ok = gate.cli(&verify);
    assert_eq!(
        ok.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    assert!(String::from_utf8_lossy(&ok.stdout).contains("anchors: OK"));

    // Deleted local rows hide nothing: the anchor is found on the gateway.
    gate.psql("DELETE FROM audit_anchors");
    let ok = gate.cli(&verify);
    assert_eq!(
        ok.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&ok.stdout)
    );
    assert!(String::from_utf8_lossy(&ok.stdout).contains("anchors: OK (1 checked)"));

    // A gateway that does not answer: the anchors are unchecked (3).
    let arlocal = gate.services.arlocal.clone();
    gate.cluster
        .set("RUSTDRIVE_ARWEAVE__GATEWAY_URL", "http://127.0.0.1:9");
    let down = gate.cli(&verify);
    gate.cluster.set("RUSTDRIVE_ARWEAVE__GATEWAY_URL", &arlocal);
    assert_eq!(
        down.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&down.stdout)
    );

    // The anchored checkpoint rewritten by the table owner: verification fails at its seq.
    gate.psql(&format!(
        "ALTER TABLE audit_checkpoints DISABLE TRIGGER USER; \
         UPDATE audit_checkpoints SET entry_hash = sha256(entry_hash) WHERE seq = {seq}; \
         ALTER TABLE audit_checkpoints ENABLE TRIGGER USER;"
    ));
    let failed = gate.cli(&verify);
    assert_eq!(failed.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(stderr.contains(&format!("seq {seq}")), "{stderr}");
}

async fn rustdrive_site_serves_then_unpublishes(gate: &Gate) {
    let (folder, _) = gate.site_folder("plain").await;
    let slug = format!("gate-{}", nodes::run_nonce() % 1_000_000);
    let site = gate.publish(folder, SiteTarget::Rustdrive, &slug).await;
    assert_eq!(site.state, SiteState::Published);
    let (client, base) = gate.site_client(&slug);
    let response = client.get(format!("{base}/")).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.headers().get("set-cookie").is_none(), "no cookies");
    assert!(response.headers().get("content-security-policy").is_some());
    assert_eq!(response.text().await.unwrap(), INDEX);

    gate.admin.unpublish_site(folder).await.unwrap();
    let start = Instant::now();
    loop {
        let status = client
            .get(format!("{base}/"))
            .send()
            .await
            .unwrap()
            .status();
        if status == 404 {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "still {status} after 60 s"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

async fn ipfs_site_resolves(gate: &Gate) {
    let (folder, _) = gate.site_folder("on-ipfs").await;
    let slug = format!("ipfs-{}", nodes::run_nonce() % 1_000_000);
    gate.publish(folder, SiteTarget::Ipfs, &slug).await;
    let site = gate.published(folder).await;
    let (root, name) = (site.ipfs_root_cid.unwrap(), site.ipns_name.unwrap());
    let resolved = nodes::kubo_rpc(&gate.services.kubo, "name/resolve?nocache=true", &name).await;
    assert_eq!(resolved["Path"], format!("/ipfs/{root}"));
    let path = format!("{root}/index.html");
    let index = nodes::kubo_rpc_raw(&gate.services.kubo, "cat", &path).await;
    assert_eq!(index, INDEX.as_bytes());
}

async fn arweave_site_is_served_by_its_manifest(gate: &Gate) {
    let (folder, _) = gate.site_folder("on-arweave").await;
    let slug = format!("ar-{}", nodes::run_nonce() % 1_000_000);
    gate.publish(folder, SiteTarget::Arweave, &slug).await;
    let site = gate.published(folder).await;
    let manifest = site.arweave_manifest_id.unwrap();
    let url = format!("{}/{manifest}/index.html", gate.services.arlocal);
    let index = gate
        .mined("arlocal serves the manifest's index", || async {
            let (status, body) = nodes::get(&url).await;
            (status == 200).then_some(body)
        })
        .await;
    assert_eq!(index, INDEX.as_bytes());
}
