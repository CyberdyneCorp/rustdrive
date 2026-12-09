//! Archives on arlocal (tasks 3.4 and 7.2): a full archive and an anchor-only archive, each
//! estimated, confirmed with its token, uploaded by `arweave.upload` and confirmed by
//! `arweave.poll` after arlocal mines; the reservation is settled. The full item is the stored
//! ciphertext; the anchor item is the plaintext's SHA-256, size, MIME type and time, no bytes.

use std::sync::Arc;

use rustdrive_application::RequestContext;
use rustdrive_application::fakes::FakeWorld;
use rustdrive_application::jobs::JobHandler;
use rustdrive_application::ports::ArweavePort;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::publishing::Publishing;
use rustdrive_application::usecases::arweave::archive::{ArchiveInput, ArchiveOutcome, archive};
use rustdrive_application::usecases::arweave::poll::PollJob;
use rustdrive_application::usecases::arweave::upload::{ArchiveJobPorts, UploadJob};
use rustdrive_application::usecases::upload::testing::{provision_keys, upload_bytes};
use rustdrive_domain::{
    ArchiveMode, ArchiveState, ArweaveArchive, EventKind, LedgerKind, NodeId, OrgId, Permission,
    SubjectId, Winston,
};
use sha2::{Digest as _, Sha256};

use crate::nodes;

/// What the operator grants: far above arlocal's price for a few kilobytes.
const GRANT: u64 = 1_000_000_000_000;

pub struct Archiver {
    pub world: FakeWorld,
    pub publishing: Publishing,
    pub alice: RequestContext,
    pub arweave: Arc<dyn ArweavePort>,
}

impl Archiver {
    /// alice (granted `drive.storage.arweave_upload`), credits, and `arweave` confirming after
    /// one block.
    pub async fn new(arweave: Arc<dyn ArweavePort>) -> Self {
        let world = nodes::world();
        provision_keys(&world).await;
        let mut alice = world.ctx("alice");
        alice.permissions.insert(Permission::ArweaveUpload);
        let mut publishing = world.publishing();
        publishing.arweave = Some(arweave.clone());
        publishing.arweave_settings.confirmations = 1;
        let org = OrgId::new(format!("org-{}", world.tenant()));
        let operator = SubjectId::new("operator:cli");
        let s = &world.services;
        let granted = rustdrive_application::usecases::credits::grant(
            &*s.uow,
            &*s.clock,
            &org,
            Winston::new(GRANT),
            &operator,
        );
        granted.await.unwrap();
        Self {
            world,
            publishing,
            alice,
            arweave,
        }
    }

    pub async fn upload(&self, name: &str, plaintext: &[u8]) -> NodeId {
        let (_, root) = self.world.personal_drive("alice").await;
        let uploaded = upload_bytes(&self.world, &self.alice, root.id, name, plaintext).await;
        uploaded.node.id
    }

    async fn call(&self, file: NodeId, mode: ArchiveMode, token: Option<String>) -> ArchiveOutcome {
        let input = ArchiveInput {
            mode,
            confirmation_token: token,
        };
        let s = &self.world.services;
        archive(s, &self.publishing, &self.alice, file, input)
            .await
            .unwrap()
    }

    /// Estimates, then confirms with the estimate's token.
    pub async fn archive(&self, file: NodeId, mode: ArchiveMode) -> ArweaveArchive {
        let ArchiveOutcome::Estimate(estimate) = self.call(file, mode, None).await else {
            panic!("expected an estimate");
        };
        assert!(estimate.cost.get() > 0);
        let token = Some(estimate.token.token);
        let ArchiveOutcome::Started(started) = self.call(file, mode, token).await else {
            panic!("expected an archive");
        };
        assert_eq!(started.state, ArchiveState::Pending);
        started
    }

    pub fn handlers(&self) -> Vec<Arc<dyn JobHandler>> {
        let settings = self.publishing.arweave_settings;
        let ports = ArchiveJobPorts::new(&self.world.services, self.arweave.clone(), settings);
        vec![
            Arc::new(UploadJob::new(ports.clone())),
            Arc::new(PollJob::new(ports)),
        ]
    }

    pub async fn stored(&self, archive: &ArweaveArchive) -> ArweaveArchive {
        let mut tx = self.world.services.uow.begin().await.unwrap();
        let found = tx.arweave_archives().get(archive.tenant, archive.id).await;
        tx.rollback().await.unwrap();
        found.unwrap().unwrap()
    }

    pub async fn balance(&self) -> Winston {
        let mut tx = self.world.services.uow.begin().await.unwrap();
        let balance = tx.credits().balance(self.world.tenant()).await.unwrap();
        tx.rollback().await.unwrap();
        balance
    }

    pub async fn ledger(&self) -> Vec<LedgerKind> {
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
}

#[tokio::test(flavor = "multi_thread")]
async fn arlocal_archive_full_and_anchor_only_are_confirmed_after_mining() {
    let Some(url) = nodes::arlocal_url() else {
        eprintln!("RUSTDRIVE_ARLOCAL_URL is not set: skipping");
        return;
    };
    let arweave = nodes::arweave(&url).await;
    let env = Archiver::new(arweave.clone()).await;
    let plaintext = nodes::random_bytes(4096);
    let file = env.upload("ledger.bin", &plaintext).await;
    let full = env.archive(file, ArchiveMode::Full).await;
    let anchor = env.archive(file, ArchiveMode::Anchor).await;
    let reserved = Winston::new(GRANT - full.cost.get() - anchor.cost.get());
    assert_eq!(env.balance().await, reserved);

    let runner = nodes::runner(&env.world, env.handlers());
    let confirmed = || async {
        let a = env.stored(&full).await.state;
        let b = env.stored(&anchor).await.state;
        a == ArchiveState::Confirmed && b == ArchiveState::Confirmed
    };
    nodes::mine_until(&env.world, &runner, &url, confirmed).await;

    // Settled: the reservations are spent, nothing is refunded.
    assert_eq!(env.balance().await, reserved);
    let ledger = env.ledger().await;
    assert_eq!(
        ledger.iter().filter(|k| **k == LedgerKind::Settle).count(),
        2
    );
    assert!(!ledger.contains(&LedgerKind::Refund));
    let events = env.world.uow.events_of(EventKind::ArweaveConfirmed).await;
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|e| e.audited));

    // The full item is the stored ciphertext.
    let full = env.stored(&full).await;
    assert!(full.bundle_tx.is_some());
    let item = arweave
        .fetch_item(full.item_id.as_ref().unwrap())
        .await
        .unwrap();
    let ciphertext = stored_ciphertext(&env.world, &full).await;
    assert!(item[..] == ciphertext[..], "the archive is the ciphertext");
    assert!(!nodes::leaks(&item, &plaintext));

    // The anchor holds the plaintext's hash and nothing of its bytes.
    let anchor = env.stored(&anchor).await;
    let item = arweave
        .fetch_item(anchor.item_id.as_ref().unwrap())
        .await
        .unwrap();
    let proof: serde_json::Value = serde_json::from_slice(&item).unwrap();
    let mut keys: Vec<_> = proof.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["at", "mimeType", "sha256", "size"]);
    assert_eq!(proof["sha256"], hex(&Sha256::digest(&plaintext)));
    assert_eq!(proof["size"], plaintext.len());
    assert!(!nodes::leaks(&item, &plaintext));
}

async fn stored_ciphertext(world: &FakeWorld, archive: &ArweaveArchive) -> Vec<u8> {
    let mut tx = world.services.uow.begin().await.unwrap();
    let blob = tx.blobs().get(archive.tenant, archive.blob).await.unwrap();
    tx.rollback().await.unwrap();
    world
        .blobs
        .object(&blob.unwrap().object_key)
        .unwrap()
        .to_vec()
}

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}
