//! The listing and metadata use cases read through `begin_read` at the request's consistency,
//! and never begin a write transaction (phase 7, decision S7).

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rustdrive_domain::{DriveId, NodeId, ShareRole, Subject, SubjectId};

use super::scope;
use crate::error::AppError;
use crate::fakes::FakeWorld;
use crate::ports::ShareEntry;
use crate::ports::page::PageRequest;
use crate::ports::tree_repo::ChildQuery;
use crate::uow::{ReadConsistency, ReadTx, Tx, UnitOfWork, WalPosition};
use crate::usecases::metadata::{get_metadata, list_metadata};
use crate::usecases::sharing::shared_with_me::shared_with_me;
use crate::usecases::tree::{
    CreateFolder, ListChildren, create_folder, get_node, list_children, list_trash,
};
use crate::{RequestContext, Services};

/// Records the transactions use cases begin, by kind.
#[derive(Debug)]
struct Recording {
    inner: Arc<dyn UnitOfWork>,
    writes: Mutex<usize>,
    reads: Mutex<Vec<ReadConsistency>>,
}

impl Recording {
    fn reads(&self) -> Vec<ReadConsistency> {
        self.reads.lock().unwrap().clone()
    }
}

#[async_trait]
impl UnitOfWork for Recording {
    async fn begin(&self) -> Result<Box<dyn Tx>, AppError> {
        *self.writes.lock().unwrap() += 1;
        self.inner.begin().await
    }

    async fn begin_read(&self, consistency: ReadConsistency) -> Result<Box<dyn ReadTx>, AppError> {
        self.reads.lock().unwrap().push(consistency);
        self.inner.begin_read(consistency).await
    }
}

/// Alice's personal drive with a folder in it, shared with Bob through the share index.
struct Seeded {
    world: FakeWorld,
    drive: DriveId,
    root: NodeId,
}

async fn seeded() -> Seeded {
    let world = FakeWorld::new();
    let (drive, root) = world.personal_drive("alice").await;
    let cmd = CreateFolder {
        parent: root.id,
        name: "a".into(),
    };
    let folder = create_folder(&world.services, &world.ctx("alice"), cmd)
        .await
        .unwrap();
    let entry = ShareEntry {
        tenant: world.tenant(),
        subject: Subject::User(SubjectId::new("bob")),
        node: folder.id,
        role: ShareRole::Viewer,
        shared_by: SubjectId::new("alice"),
        shared_at: folder.created_at,
    };
    let mut tx = world.uow.begin().await.unwrap();
    tx.share_index().upsert(&entry).await.unwrap();
    tx.commit().await.unwrap();
    Seeded {
        world,
        drive: drive.id,
        root: root.id,
    }
}

/// The world's services with a recording unit of work.
fn recording(services: &Services) -> (Services, Arc<Recording>) {
    let uow = Arc::new(Recording {
        inner: services.uow.clone(),
        writes: Mutex::new(0),
        reads: Mutex::new(Vec::new()),
    });
    let services = Services {
        uow: uow.clone(),
        ..services.clone()
    };
    (services, uow)
}

fn children(parent: NodeId) -> ListChildren {
    ListChildren {
        parent,
        query: ChildQuery::default(),
        page: PageRequest::first(50),
    }
}

/// Every switched read: as the owner (a readable folder) and as Bob (a filtered listing of a
/// folder he cannot read, and shared-with-me). Bob's listing finds nothing he may read, so it
/// ends in a recorded 404, and the metadata document does not exist: only the transactions
/// matter here.
async fn every_read(s: &Services, alice: &RequestContext, bob: &RequestContext, at: &Seeded) {
    get_node(s, alice, at.root).await.unwrap();
    list_children(s, alice, children(at.root)).await.unwrap();
    let _ = list_children(s, bob, children(at.root)).await;
    list_trash(s, alice, at.drive, &PageRequest::first(10))
        .await
        .unwrap();
    shared_with_me(s, bob, &PageRequest::first(10))
        .await
        .unwrap();
    let _ = get_metadata(s, alice, at.root, "app.example").await;
    list_metadata(s, alice, at.root).await.unwrap();
}

#[tokio::test]
async fn listing_and_metadata_reads_use_read_transactions_at_the_request_consistency() {
    let at = seeded().await;
    let (alice, bob) = (at.world.ctx("alice"), at.world.ctx("bob"));
    let (s, uow) = recording(&at.world.services);
    let token = ReadConsistency::AtLeast(WalPosition::new(0x10));
    for consistency in [ReadConsistency::Eventual, token] {
        uow.reads.lock().unwrap().clear();
        scope(consistency, every_read(&s, &alice, &bob, &at)).await;
        let reads = uow.reads();
        assert!(reads.len() >= 7, "{reads:?}");
        assert!(reads.iter().all(|c| *c == consistency), "{reads:?}");
    }
    // The only write transactions: the audited denial of Bob's listing, once per run.
    assert_eq!(*uow.writes.lock().unwrap(), 2);
}

#[tokio::test]
async fn outside_a_request_scope_the_reads_use_the_primary() {
    let at = seeded().await;
    let (alice, bob) = (at.world.ctx("alice"), at.world.ctx("bob"));
    let (s, uow) = recording(&at.world.services);
    every_read(&s, &alice, &bob, &at).await;
    let reads = uow.reads();
    assert!(reads.len() >= 7, "{reads:?}");
    assert!(
        reads.iter().all(|c| *c == ReadConsistency::Primary),
        "{reads:?}"
    );
}
