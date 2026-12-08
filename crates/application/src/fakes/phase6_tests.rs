//! Port tests on the phase-6 fakes: the behavior wave-2 streams build on.

use std::time::Duration;

use bytes::Bytes;
use futures::{StreamExt, TryStreamExt, stream};
use rustdrive_domain::{
    AnchorState, AnchoringSettings, ArchiveMode, BlobId, Cid, CreditRef, CreditRefKind, IpfsPin,
    LedgerKind, NodeId, PinId, PinState, Site, SiteId, SitePath, SiteSlug, SiteSnapshot, SiteState,
    SiteTarget, SnapshotFile, SnapshotId, SubjectId, TenantId, Timestamp, VersionId, Winston,
};
use uuid::Uuid;

use super::{FAKE_WALLET, FakeArweave, FakeIpfs, FakeWorld};
use crate::error::ErrorCode;
use crate::ports::BlobStore;
use crate::ports::blob_store::{ByteRange, ByteStream};
use crate::ports::kms::KeyMaterial;
use crate::ports::page::PageRequest;
use crate::ports::{
    AddOptions, ArweavePort, DataItem, IpfsPinStatus, IpfsPort, ItemData, ItemQuery, ItemStatus,
    ManifestOptions, SiteItem, Submission, Tag,
};
use crate::publishing::{CiphertextSource, CiphertextStream};
use crate::uow::UnitOfWork;

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

fn body(bytes: &'static [u8]) -> ByteStream {
    stream::iter([Ok(Bytes::from_static(bytes))]).boxed()
}

fn pin(tenant: TenantId, n: u128, version: u128, state: PinState) -> IpfsPin {
    IpfsPin {
        id: PinId::from_uuid(id(n)),
        tenant,
        node: NodeId::from_uuid(id(100)),
        version: VersionId::from_uuid(id(version)),
        blob: BlobId::from_uuid(id(200)),
        cid: None,
        state,
        reason: None,
        requested_by: SubjectId::new("alice"),
        remote_state: None,
        remote_request_id: None,
        created_at: Timestamp::UNIX_EPOCH,
        updated_at: Timestamp::UNIX_EPOCH,
    }
}

/// Mirrors the Postgres repository tests: the file's records are its live ones plus the newest
/// ended one per version, newest first; orphans list `unpinning` rows last, oldest first; the
/// CID count ignores `unpinning` rows.
#[tokio::test]
async fn pin_records_per_file_orphans_and_holders_match_the_postgres_repository() {
    let world = FakeWorld::new();
    let t = world.tenant();
    let cid = FakeIpfs::cid_of(b"sealed");
    let at = |minute: u64| Timestamp::UNIX_EPOCH + Duration::from_secs(minute * 60);
    let row = |n: u128, version: u128, state: PinState, minute: u64| {
        let mut p = pin(t, n, version, state);
        p.created_at = at(minute);
        p.cid = matches!(state, PinState::Pinned | PinState::Unpinning).then(|| cid.clone());
        p
    };
    let mut tx = world.uow.begin().await.unwrap();
    for p in [
        row(1, 10, PinState::Failed, 0),
        row(2, 10, PinState::Unpinned, 1),
        row(3, 10, PinState::Pinned, 2),
        row(4, 11, PinState::Unpinned, 3),
        row(5, 11, PinState::Failed, 4),
        row(6, 12, PinState::Unpinning, 0),
        row(7, 13, PinState::Pinned, 5),
    ] {
        tx.ipfs_pins().insert(&p).await.unwrap();
    }
    let ids = |pins: Vec<IpfsPin>| -> Vec<u128> {
        pins.iter().map(|p| p.id.as_uuid().as_u128()).collect()
    };
    let file = NodeId::from_uuid(id(100));
    let records = tx.ipfs_pins().for_file(t, file).await.unwrap();
    assert_eq!(
        ids(records),
        [7, 5, 3, 6],
        "live ones and the newest ended per version"
    );
    let orphans = tx.ipfs_pins().orphans(10).await.unwrap();
    assert_eq!(ids(orphans), [3, 7, 6], "unpinning last, oldest first");
    let first = tx.ipfs_pins().orphans(1).await.unwrap();
    assert_eq!(ids(first), [3]);
    let holders = tx
        .ipfs_pins()
        .count_live_with_cid(t, &cid, PinId::from_uuid(id(0)))
        .await
        .unwrap();
    assert_eq!(
        holders, 2,
        "rows 3 and 7; the unpinning row 6 does not hold it"
    );
}

#[tokio::test]
async fn one_live_pin_per_version_and_the_cid_count_ignores_ended_pins() {
    let world = FakeWorld::new();
    let t = world.tenant();
    let cid = FakeIpfs::cid_of(b"sealed");
    let mut tx = world.uow.begin().await.unwrap();
    let mut first = pin(t, 1, 10, PinState::Pinned);
    first.cid = Some(cid.clone());
    tx.ipfs_pins().insert(&first).await.unwrap();
    let again = tx
        .ipfs_pins()
        .insert(&pin(t, 2, 10, PinState::Pinning))
        .await;
    assert_eq!(again.unwrap_err().code(), ErrorCode::Conflict);
    let mut other = pin(t, 3, 11, PinState::Unpinned);
    other.cid = Some(cid.clone());
    tx.ipfs_pins().insert(&other).await.unwrap();
    let live = tx
        .ipfs_pins()
        .count_live_with_cid(t, &cid, other.id)
        .await
        .unwrap();
    assert_eq!(live, 1, "the pinned row still references the CID");
    let alone = tx
        .ipfs_pins()
        .count_live_with_cid(t, &cid, first.id)
        .await
        .unwrap();
    assert_eq!(alone, 0, "the unpinned row does not hold it");
    let orphans = tx.ipfs_pins().orphans(10).await.unwrap();
    assert_eq!(
        orphans.len(),
        1,
        "version 10 does not exist in the fake database"
    );
}

#[tokio::test]
async fn credits_reserve_settle_and_refund_once_and_never_overdraw() {
    let world = FakeWorld::new();
    let t = world.tenant();
    let at = Timestamp::UNIX_EPOCH;
    let op = SubjectId::new("operator");
    let archive = CreditRef {
        kind: CreditRefKind::Archive,
        id: id(1),
    };
    let site = CreditRef {
        kind: CreditRefKind::Site,
        id: id(2),
    };
    let mut tx = world.uow.begin().await.unwrap();
    let credits = tx.credits();
    assert_eq!(credits.balance(t).await.unwrap(), Winston::ZERO);
    credits.grant(t, Winston::new(100), &op, at).await.unwrap();
    assert_eq!(
        credits
            .reserve(t, Winston::new(70), archive, None, at)
            .await
            .unwrap(),
        Winston::new(30)
    );
    let over = credits
        .reserve(t, Winston::new(31), site, None, at)
        .await
        .unwrap_err();
    assert_eq!(over.code(), ErrorCode::InsufficientCredits);
    assert!(credits.settle(t, archive, at).await.unwrap());
    assert!(!credits.settle(t, archive, at).await.unwrap());
    assert!(
        !credits.refund(t, archive, at).await.unwrap(),
        "settled: nothing to refund"
    );
    credits
        .reserve(t, Winston::new(30), site, None, at)
        .await
        .unwrap();
    assert!(credits.refund(t, site, at).await.unwrap());
    assert_eq!(credits.balance(t).await.unwrap(), Winston::new(30));
    let ledger = credits.ledger(t, &PageRequest::first(10)).await.unwrap();
    let kinds: Vec<LedgerKind> = ledger.items.iter().map(|e| e.kind).collect();
    let expected = [
        LedgerKind::Refund,
        LedgerKind::Reserve,
        LedgerKind::Settle,
        LedgerKind::Reserve,
        LedgerKind::Grant,
    ];
    assert_eq!(kinds, expected);
}

fn site(tenant: TenantId, n: u128, folder: u128, slug: &str) -> Site {
    Site {
        id: SiteId::from_uuid(id(n)),
        tenant,
        folder: NodeId::from_uuid(id(folder)),
        slug: SiteSlug::parse(slug, &[]).unwrap(),
        target: SiteTarget::Rustdrive,
        state: SiteState::Published,
        current_snapshot: None,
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
        published_by: SubjectId::new("alice"),
        published_at: Timestamp::UNIX_EPOCH,
        unpublished_at: None,
    }
}

#[tokio::test]
async fn slugs_are_unique_across_tenants_among_live_sites() {
    let world = FakeWorld::new();
    let mut tx = world.uow.begin().await.unwrap();
    let mut blog = site(world.tenant(), 1, 10, "blog");
    tx.sites().insert(&blog).await.unwrap();
    let taken = tx
        .sites()
        .insert(&site(world.other_tenant(), 2, 20, "blog"))
        .await;
    assert_eq!(taken.unwrap_err().code(), ErrorCode::SlugTaken);
    let same_folder = tx
        .sites()
        .insert(&site(world.tenant(), 3, 10, "docs"))
        .await;
    assert_eq!(same_folder.unwrap_err().code(), ErrorCode::Conflict);
    blog.state = SiteState::Unpublished;
    assert!(tx.sites().update(&blog).await.unwrap());
    tx.sites()
        .insert(&site(world.other_tenant(), 2, 20, "blog"))
        .await
        .unwrap();
    let found = tx
        .sites()
        .by_slug(&SiteSlug::parse("blog", &[]).unwrap())
        .await
        .unwrap();
    assert_eq!(found.unwrap().tenant, world.other_tenant());
}

#[tokio::test]
async fn snapshot_files_are_found_by_path_and_prefix() {
    let world = FakeWorld::new();
    let t = world.tenant();
    let snapshot = SiteSnapshot {
        id: SnapshotId::from_uuid(id(1)),
        tenant: t,
        site: SiteId::from_uuid(id(2)),
        file_count: 3,
        total_bytes: 30,
        created_by: SubjectId::new("alice"),
        created_at: Timestamp::UNIX_EPOCH,
    };
    let file = |path: &str| SnapshotFile {
        tenant: t,
        snapshot: snapshot.id,
        path: SitePath::from_request(path).unwrap(),
        node: NodeId::from_uuid(id(3)),
        version: VersionId::from_uuid(id(4)),
        blob: BlobId::from_uuid(id(5)),
        size: 10,
        mime_type: "text/html".into(),
    };
    let files = [
        file("/index.html"),
        file("/docs/a.html"),
        file("/docs-old/b.html"),
    ];
    let mut tx = world.uow.begin().await.unwrap();
    tx.site_snapshots().insert(&snapshot, &files).await.unwrap();
    let again = tx.site_snapshots().insert(&snapshot, &files).await;
    assert_eq!(again.unwrap_err().code(), ErrorCode::Conflict);
    let docs = SitePath::from_request("/docs").unwrap();
    let under = tx
        .site_snapshots()
        .files_under(t, snapshot.id, &docs, 10)
        .await
        .unwrap();
    assert_eq!(under.len(), 1, "docs-old is not under docs");
    let all = tx
        .site_snapshots()
        .files_under(t, snapshot.id, &SitePath::root(), 10)
        .await;
    assert_eq!(all.unwrap().len(), 3);
    let index = SitePath::root().index().unwrap();
    assert!(
        tx.site_snapshots()
            .file(t, snapshot.id, &index)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn anchoring_defaults_to_disabled_and_anchors_are_newest_first() {
    let world = FakeWorld::new();
    let t = world.tenant();
    let mut tx = world.uow.begin().await.unwrap();
    assert!(!tx.anchoring_settings().get(t).await.unwrap().enabled);
    let on = AnchoringSettings {
        enabled: true,
        ..AnchoringSettings::disabled(t)
    };
    tx.anchoring_settings().put(&on).await.unwrap();
    assert_eq!(tx.anchoring_settings().enabled().await.unwrap(), [on]);
    for seq in [3, 9] {
        let anchor = rustdrive_domain::AuditAnchor {
            tenant: t,
            checkpoint_seq: seq,
            state: AnchorState::Pending,
            item_id: None,
            bundle_tx: None,
            cost: Winston::new(5),
            submitted_at: None,
            confirmed_at: None,
        };
        assert!(tx.audit_anchors().insert(&anchor).await.unwrap());
        assert!(!tx.audit_anchors().insert(&anchor).await.unwrap());
    }
    let newest = tx.audit_anchors().newest(t).await.unwrap().unwrap();
    assert_eq!(newest.checkpoint_seq, 9);
    let other = tx
        .audit_anchors()
        .newest(world.other_tenant())
        .await
        .unwrap();
    assert!(other.is_none());
}

#[tokio::test]
async fn fake_ipfs_adds_pins_and_publishes_names() {
    let world = FakeWorld::new();
    let ipfs = &world.ipfs;
    world
        .blobs
        .put("t/obj", body(b"sealed bytes"), 12)
        .await
        .unwrap();
    let content = CiphertextStream::open(&*world.blobs, "t/obj", 12)
        .await
        .unwrap();
    let cid = ipfs.add(content, AddOptions::default()).await.unwrap();
    assert_eq!(cid, FakeIpfs::cid_of(b"sealed bytes"));
    assert_eq!(
        ipfs.pin_status(&cid).await.unwrap(),
        IpfsPinStatus::NotPinned
    );
    ipfs.pin(&cid).await.unwrap();
    assert_eq!(ipfs.pin_status(&cid).await.unwrap(), IpfsPinStatus::Pinned);
    let range = ByteRange::new(7, 100).unwrap();
    let tail: Vec<Bytes> = ipfs
        .cat_range(&cid, range)
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(tail.concat(), b"bytes");
    let key = KeyMaterial::new(vec![7; 32]);
    let name = ipfs.import_key("rd-site", &key).await.unwrap();
    assert_eq!(ipfs.import_key("rd-site", &key).await.unwrap(), name);
    let lifetime = Duration::from_hours(48);
    assert_eq!(
        ipfs.name_publish("rd-site", &cid, lifetime).await.unwrap(),
        name
    );
    assert_eq!(ipfs.resolve(&name), Some((cid.clone(), lifetime)));
    ipfs.unpin(&cid).await.unwrap();
    assert!(ipfs.pins().is_empty());

    let scripted =
        Cid::parse("bafkreiaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
    ipfs.answer_next_add(scripted.clone());
    let content = CiphertextStream::open(&*world.blobs, "t/obj", 12)
        .await
        .unwrap();
    assert_eq!(
        ipfs.add(content, AddOptions::default()).await.unwrap(),
        scripted
    );
    ipfs.go_down();
    assert_eq!(
        ipfs.readiness().await.unwrap_err().code(),
        ErrorCode::Unavailable
    );
}

#[tokio::test]
async fn fake_arweave_stores_items_confirms_and_finds_them_by_tag() {
    let world = FakeWorld::new();
    let arweave = FakeArweave::default();
    world
        .blobs
        .put("t/obj", body(b"ciphertext"), 10)
        .await
        .unwrap();
    assert_eq!(arweave.price(10).await.unwrap(), Winston::new(10));
    let full = DataItem {
        tags: vec![
            Tag::new("App-Name", "Rustdrive"),
            Tag::new("Encrypted", "true"),
        ],
        data: ItemData::Ciphertext(CiphertextSource::new(world.blobs.clone(), "t/obj", 10)),
    };
    let anchor = DataItem {
        tags: vec![
            Tag::new("App-Name", "Rustdrive"),
            Tag::new("Type", "audit-checkpoint"),
        ],
        data: ItemData::Bytes(Bytes::from_static(b"{\"seq\":1}")),
    };
    let submission = arweave.submit(vec![full, anchor]).await.unwrap();
    assert_eq!(submission.item_ids.len(), 2);
    assert_eq!(
        arweave.status(&submission).await.unwrap(),
        ItemStatus::Pending
    );
    arweave.confirm(&submission, 10);
    let confirmed = arweave.status(&submission).await.unwrap();
    assert_eq!(confirmed, ItemStatus::Confirmed { confirmations: 10 });
    let data = arweave.fetch_item(&submission.item_ids[0]).await.unwrap();
    assert_eq!(data, Bytes::from_static(b"ciphertext"));
    let query = ItemQuery {
        tags: vec![Tag::new("Type", "audit-checkpoint")],
        owner: FAKE_WALLET.into(),
        after: None,
    };
    let found = arweave.query(&query).await.unwrap();
    assert_eq!(found.items.len(), 1);
    assert_eq!(found.items[0].id, submission.item_ids[1]);
    arweave.go_down();
    assert_eq!(
        arweave.query(&query).await.unwrap_err().code(),
        ErrorCode::Unavailable
    );
}

#[tokio::test]
async fn fake_arweave_writes_a_path_manifest_with_the_index_as_fallback() {
    let arweave = FakeArweave::default();
    let file = |path: &str, bytes: &'static [u8]| SiteItem {
        path: SitePath::from_request(path).unwrap(),
        item: DataItem {
            tags: vec![Tag::new("Content-Type", "text/html")],
            data: ItemData::Bytes(Bytes::from_static(bytes)),
        },
    };
    let options = ManifestOptions {
        index: SitePath::root().index().unwrap(),
        fallback: true,
    };
    let site = arweave
        .submit_site(
            vec![file("/index.html", b"<h1>hi</h1>"), file("/a.html", b"a")],
            options,
        )
        .await
        .unwrap();
    assert_eq!(
        site.files.item_ids.len(),
        3,
        "two files and the manifest, together"
    );
    assert_eq!(site.files.item_ids.last(), Some(&site.manifest_id));
    let manifest: serde_json::Value =
        serde_json::from_slice(&arweave.fetch_item(&site.manifest_id).await.unwrap()).unwrap();
    assert_eq!(manifest["manifest"], "arweave/paths");
    assert_eq!(manifest["index"]["path"], "index.html");
    let index_id = manifest["paths"]["index.html"]["id"].clone();
    assert_eq!(manifest["fallback"]["id"], index_id);
    assert_eq!(ArchiveMode::parse("anchor"), Some(ArchiveMode::Anchor));

    // As the adapter: an index outside the files is refused, and nothing is stored.
    let before = arweave.items().len();
    let options = ManifestOptions {
        index: SitePath::root().index().unwrap(),
        fallback: true,
    };
    let err = arweave
        .submit_site(vec![file("/a.html", b"a")], options)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);
    assert_eq!(arweave.items().len(), before);
    let empty = Submission {
        item_ids: Vec::new(),
        bundle_tx: None,
    };
    assert_eq!(arweave.status(&empty).await.unwrap(), ItemStatus::NotFound);
}
