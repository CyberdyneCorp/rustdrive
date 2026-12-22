//! The contract every [`RetentionRepo`](crate::ports::RetentionRepo) and
//! [`LegalHoldRepo`](crate::ports::LegalHoldRepo) passes (retention task 1.6).
//!
//! One list of cases, expanded by [`retention_contract_tests!`](crate::retention_contract_tests)
//! into one test per case, runs on the fakes (this crate's tests) and on `PostgreSQL`
//! (`crates/adapters/postgres/tests/retention.rs`). Each case gets a fresh database with the
//! tenant of [`World`], seeded through the ports.

pub mod due;

use std::sync::Arc;

use rustdrive_domain::retention::{
    EffectivePolicy, PolicyRevision, PolicyRules, PolicyScope, TrashPeriod,
};
use rustdrive_domain::{
    Blob, BlobId, BlobState, Cipher, Deletion, Drive, DriveId, DriveKind, DriveSlug, HeldTarget,
    HoldId, HoldTarget, KekState, KekVersion, LegalHold, NewNode, Node, NodeId, NodeKind, NodeName,
    OrgId, PolicyId, SubjectId, Tenant, TenantId, TenantKek, Timestamp, Version, VersionId,
};
use time::Duration;
use time::macros::datetime;
use uuid::Uuid;

use crate::ports::page::PageRequest;
use crate::ports::{DeletionScope, Departure, HoldSummary, NewPolicyRevision, ScopePolicy};
use crate::uow::{Tx, UnitOfWork};
use crate::{AppError, ErrorCode};

const AT: Timestamp = datetime!(2026-12-16 12:00 UTC);

/// Expands into one `#[tokio::test]` per contract case. `$database` is a future of
/// `Option<(Arc<dyn UnitOfWork>, guard)>` on an empty database, with whatever keeps it alive;
/// `None` skips (no database configured).
#[macro_export]
macro_rules! retention_contract_tests {
    ($database:expr) => {
        $crate::retention_contract_tests!(@cases $database;
            without_holds_nothing_is_preserved,
            a_folder_hold_covers_everything_below_it,
            a_drive_hold_covers_the_drive,
            a_user_hold_covers_their_drive_and_their_versions_anywhere,
            a_user_without_content_holds_nothing,
            a_quarantined_upload_is_not_covered_until_it_passes,
            new_content_in_a_held_folder_is_covered,
            overlapping_holds_protect_until_the_last_is_lifted,
            a_lifted_hold_stops_automatic_deletion_only,
            targets_are_added_once,
            only_an_active_hold_takes_targets,
            holds_are_listed_newest_first,
            a_node_leaving_a_held_folder_stays_held,
            a_move_within_the_held_folder_adds_no_target,
            a_node_leaving_a_folder_in_its_release_grace_keeps_the_grace,
            a_delete_in_parts_shows_on_the_nodes_it_touched,
            another_tenants_holds_do_not_count,
            another_tenant_reaches_no_hold,
            policies_resolve_along_the_folders,
            a_policy_without_rules_removes_it,
            a_pending_policy_waits_for_its_time,
            a_pending_policy_is_cancelled_or_replaced,
            policies_name_only_the_tenants_folders,
            a_folders_policy_goes_with_the_folder);
    };
    (@cases $database:expr; $($case:ident),+) => {
        $(
            #[tokio::test]
            async fn $case() {
                let Some((uow, _guard)) = $database.await else { return };
                let world = $crate::retention::contract::World::seed(uow).await;
                $crate::retention::contract::cases::$case(&world).await;
            }
        )+
    };
}

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

fn user(name: &str) -> SubjectId {
    SubjectId::new(name)
}

/// A tenant with a shared drive and Alice's personal one. Files are named after what they prove:
///
/// ```text
/// team/            docs/       a.txt  (version 1 by alice: blob 1; version 2 by bob: blob 2)
///                              sub/   b.txt  (carol: blob 1, the same content as a.txt's first)
///                  other/      c.txt  (carol: blob 3)
/// alice's drive/   p.txt       (bob: blob 4)
/// ```
#[derive(Debug)]
pub struct World {
    pub uow: Arc<dyn UnitOfWork>,
    pub tenant: TenantId,
    pub team: NodeId,
    pub docs: NodeId,
    pub a: NodeId,
    pub a1: VersionId,
    pub a2: VersionId,
    pub sub: NodeId,
    pub b: NodeId,
    pub other: NodeId,
    pub c: NodeId,
    pub alice_drive: NodeId,
    pub p: NodeId,
}

/// Where a node is created, and what it is.
struct Place<'a> {
    parent: &'a Node,
    n: u128,
    name: &'a str,
    kind: NodeKind,
}

impl World {
    /// Seeds the tenant on an empty database.
    pub async fn seed(uow: Arc<dyn UnitOfWork>) -> Self {
        let tenant = TenantId::from_uuid(id(0x7E));
        let mut tx = uow.begin().await.expect("begin");
        let seed = tx.as_mut();
        insert_tenant(seed, tenant, "t7e").await;
        let team = insert_drive(seed, tenant, 0xD1, DriveKind::Shared).await;
        let mine = DriveKind::Personal {
            owner: user("alice"),
        };
        let alice_drive = insert_drive(seed, tenant, 0xD2, mine).await;
        let docs = insert_node(seed, folder(&team, 0x10, "docs")).await;
        let sub = insert_node(seed, folder(&docs, 0x12, "sub")).await;
        let other = insert_node(seed, folder(&team, 0x20, "other")).await;
        let (a, versions) = insert_file(seed, &docs, 0x11, &[(1, "alice"), (2, "bob")]).await;
        let (b, _) = insert_file(seed, &sub, 0x13, &[(1, "carol")]).await;
        let (c, _) = insert_file(seed, &other, 0x21, &[(3, "carol")]).await;
        let (p, _) = insert_file(seed, &alice_drive, 0x30, &[(4, "bob")]).await;
        tx.commit().await.expect("commit the seed");
        Self {
            uow,
            tenant,
            team: team.id,
            docs: docs.id,
            a,
            a1: versions[0],
            a2: versions[1],
            sub: sub.id,
            b,
            other: other.id,
            c,
            alice_drive: alice_drive.id,
            p,
        }
    }

    async fn begin(&self) -> Box<dyn Tx> {
        self.uow.begin().await.expect("begin")
    }

    /// Places hold `n` on `targets`, as the admin.
    pub async fn hold(&self, n: u128, targets: &[HoldTarget]) -> HoldId {
        let hold = LegalHold {
            id: HoldId::from_uuid(id(n)),
            tenant: self.tenant,
            name: format!("Case {n}"),
            reason: "litigation".into(),
            placed_by: user("admin"),
            placed_at: AT + Duration::minutes(i64::try_from(n).unwrap_or(0)),
            release: None,
        };
        let mut tx = self.begin().await;
        tx.legal_holds().insert(&hold).await.expect("place");
        let added = tx
            .legal_holds()
            .add_targets(self.tenant, hold.id, targets, &user("admin"), AT)
            .await
            .expect("add the targets");
        assert_eq!(added, targets);
        tx.commit().await.expect("commit the hold");
        hold.id
    }

    pub async fn release(&self, hold: HoldId) -> Option<LegalHold> {
        let mut tx = self.begin().await;
        let lifted = tx
            .legal_holds()
            .release(self.tenant, hold, &user("admin"), "settled")
            .await
            .expect("lift");
        tx.commit().await.expect("commit the release");
        lifted
    }

    /// Whether `scope` is preserved from a requested and from an automatic deletion.
    async fn kept(&self, scope: DeletionScope<'_>) -> (bool, bool) {
        let mut tx = self.begin().await;
        let mut kept = Vec::new();
        for deletion in [Deletion::Requested, Deletion::Automatic] {
            let preserved = tx
                .retention()
                .is_preserved(self.tenant, scope, deletion)
                .await;
            kept.push(preserved.expect("is_preserved"));
        }
        (kept[0], kept[1])
    }

    /// The nodes whose subtree is preserved from a requested deletion, by name.
    async fn kept_subtrees(&self) -> Vec<&'static str> {
        let all = [
            ("team", self.team),
            ("docs", self.docs),
            ("a", self.a),
            ("sub", self.sub),
            ("b", self.b),
            ("other", self.other),
            ("c", self.c),
            ("alice's", self.alice_drive),
            ("p", self.p),
        ];
        let ids: Vec<NodeId> = all.iter().map(|(_, node)| *node).collect();
        let mut tx = self.begin().await;
        let kept = tx
            .retention()
            .preserved_among(self.tenant, &ids, Deletion::Requested)
            .await
            .expect("preserved_among");
        for (name, node) in all {
            let one = tx
                .retention()
                .is_preserved(
                    self.tenant,
                    DeletionScope::Subtree(node),
                    Deletion::Requested,
                )
                .await
                .expect("is_preserved");
            assert_eq!(one, kept.contains(&node), "{name}: one by one and together");
        }
        all.iter()
            .filter(|(_, node)| kept.contains(node))
            .map(|(name, _)| *name)
            .collect()
    }

    /// The blobs (1 to 4) that may not be shredded.
    async fn kept_blobs(&self) -> Vec<u128> {
        let mut kept = Vec::new();
        for n in 1..=4 {
            if self.kept(DeletionScope::Blob(blob_id(n))).await.0 {
                kept.push(n);
            }
        }
        kept
    }

    async fn kept_version(&self, version: VersionId) -> bool {
        self.kept(DeletionScope::Versions(&[version])).await.0
    }

    /// Hides `node` until its scan passes, or shows it again.
    async fn set_quarantined(&self, node: NodeId, quarantined: bool) {
        let mut tx = self.begin().await;
        let done = if quarantined {
            tx.tree().quarantine(self.tenant, node).await
        } else {
            tx.tree().release_quarantine(self.tenant, node).await
        };
        done.expect("change the quarantine");
        tx.commit().await.expect("commit");
    }

    /// A second tenant, with nothing in it.
    async fn second_tenant(&self) -> TenantId {
        let tenant = TenantId::from_uuid(id(0x7F));
        let mut tx = self.begin().await;
        insert_tenant(tx.as_mut(), tenant, "t7f").await;
        tx.commit().await.expect("commit the second tenant");
        tenant
    }

    async fn node(&self, node: NodeId) -> Node {
        let mut tx = self.begin().await;
        let found = tx.tree().get(self.tenant, node).await.expect("get");
        found.expect("the node")
    }

    async fn summary(&self, hold: HoldId) -> HoldSummary {
        let mut tx = self.begin().await;
        let found = tx.legal_holds().get(self.tenant, hold).await.expect("get");
        found.expect("the hold")
    }

    /// Adds targets as Eve, a minute after the hold's.
    async fn add_targets(
        &self,
        hold: HoldId,
        targets: &[HoldTarget],
    ) -> Result<Vec<HoldTarget>, AppError> {
        let at = AT + Duration::minutes(1);
        let mut tx = self.begin().await;
        let added = tx
            .legal_holds()
            .add_targets(self.tenant, hold, targets, &user("eve"), at)
            .await?;
        tx.commit().await?;
        Ok(added)
    }

    /// What the hold is on, read in pages of two.
    async fn targets(&self, hold: HoldId) -> Vec<HeldTarget> {
        let mut tx = self.begin().await;
        let (mut targets, mut page) = (Vec::new(), PageRequest::first(2));
        loop {
            let read = tx.legal_holds().targets(self.tenant, hold, &page).await;
            let read = read.expect("targets");
            assert!(read.items.len() <= 2);
            targets.extend(read.items);
            let Some(next) = read.next else {
                return targets;
            };
            page = PageRequest::after(next, 2);
        }
    }

    /// The tenant's holds, read one by one.
    async fn holds(&self, active_only: bool) -> Vec<HoldId> {
        let mut tx = self.begin().await;
        let (mut holds, mut page) = (Vec::new(), PageRequest::first(1));
        loop {
            let read = tx.legal_holds().list(self.tenant, active_only, &page).await;
            let read = read.expect("list");
            holds.extend(read.items.iter().map(|s| s.hold.id));
            let Some(next) = read.next else {
                return holds;
            };
            page = PageRequest::after(next, 1);
        }
    }

    async fn policy(&self, scope: PolicyScope, at: Timestamp) -> ScopePolicy {
        let mut tx = self.begin().await;
        let policy = tx.retention().policy(self.tenant, scope, at).await;
        policy.expect("policy")
    }

    async fn policies(&self, at: Timestamp) -> Vec<ScopePolicy> {
        let mut tx = self.begin().await;
        let policies = tx.retention().policies(self.tenant, at).await;
        policies.expect("policies")
    }

    async fn cancel_pending(&self, scope: PolicyScope, at: Timestamp) -> Option<PolicyRevision> {
        let mut tx = self.begin().await;
        let cancelled = tx
            .retention()
            .cancel_pending_policy(self.tenant, scope, &user("eve"), at)
            .await;
        tx.commit().await.expect("commit");
        cancelled.expect("cancel")
    }

    /// The days `node` stays in the trash by the policies in force at `at`; 30 without any.
    async fn trash_days(&self, node: NodeId, at: Timestamp) -> u32 {
        let mut tx = self.begin().await;
        let chain = tx.retention().policy_chain(self.tenant, node, at).await;
        let chain = chain.expect("policy_chain");
        match EffectivePolicy::resolve(&chain, TrashPeriod::Days(30))
            .trash
            .value
        {
            TrashPeriod::Days(days) => days,
            TrashPeriod::Forever => u32::MAX,
        }
    }

    async fn active_holds(&self) -> u64 {
        let mut tx = self.begin().await;
        let row = tx.retention().lock_shared(self.tenant).await;
        row.expect("lock_shared").active_holds
    }

    /// Moves `node` under `parent` as a move does, and returns the holds that followed it.
    async fn relocate(&self, node: NodeId, parent: NodeId) -> Vec<HoldId> {
        let mut tx = self.begin().await;
        let departure = Departure {
            tenant: self.tenant,
            node,
            new_parent: parent,
            by: Some(&user("dave")),
            at: AT,
        };
        let followed = tx.legal_holds().follow_move(departure).await;
        let row = tx.tree().get(self.tenant, node).await.expect("get");
        let row = row.expect("the moved node");
        tx.tree().move_subtree(&row, parent).await.expect("move");
        tx.commit().await.expect("commit the move");
        followed.expect("follow_move")
    }

    /// Stores rules for `scope` at `created`, in force `delay` later.
    async fn set_policy(
        &self,
        n: u128,
        scope: PolicyScope,
        rules: PolicyRules,
        created: Timestamp,
        delay: Duration,
    ) -> PolicyRevision {
        let mut tx = self.begin().await;
        let new = NewPolicyRevision {
            id: PolicyId::from_uuid(id(n)),
            tenant: self.tenant,
            scope,
            rules,
            effective_at: created + delay,
            created_by: user("admin"),
            created_at: created,
        };
        let stored = tx.retention().add_policy(&new).await.expect("add_policy");
        tx.commit().await.expect("commit the policy");
        assert_eq!((stored.scope, stored.rules), (scope, rules));
        stored
    }
}

pub(crate) fn blob_id(n: u128) -> BlobId {
    BlobId::from_uuid(id(0xB0 + n))
}

fn node_name(name: &str) -> NodeName {
    NodeName::parse(name).expect("a valid name")
}

fn folder<'a>(parent: &'a Node, n: u128, name: &'a str) -> Place<'a> {
    Place {
        parent,
        n,
        name,
        kind: NodeKind::Folder,
    }
}

pub(crate) async fn insert_tenant(tx: &mut dyn Tx, tenant: TenantId, short: &str) {
    let row = Tenant {
        id: tenant,
        org: OrgId::new(format!("org-{short}")),
        name: "Org".into(),
        short_id: short.into(),
        cipher: Cipher::default(),
        kms_key_id: "master".into(),
        convergence_secret_wrapped: vec![1],
        locator_secret_wrapped: vec![2],
        object_secret_wrapped: vec![3],
        quota_bytes: None,
        created_at: AT,
    };
    let stored = tx.tenants().insert_if_absent(&row).await;
    assert_eq!(stored.expect("insert the tenant").id, tenant);
    let kek = TenantKek {
        tenant,
        version: KekVersion::FIRST,
        wrapped: Some(vec![1]),
        kms_key_id: "master".into(),
        state: KekState::Active,
        created_at: AT,
    };
    tx.tenants().insert_kek(&kek).await.expect("insert the KEK");
}

/// A file with a version per `(blob, creator)`; returns it and its versions.
async fn insert_file(
    tx: &mut dyn Tx,
    parent: &Node,
    n: u128,
    versions: &[(u128, &str)],
) -> (NodeId, Vec<VersionId>) {
    let name = format!("{n:x}.txt");
    let place = Place {
        kind: NodeKind::File,
        ..folder(parent, n, &name)
    };
    let file = insert_node(tx, place).await;
    let mut ids = Vec::new();
    for (number, (blob, by)) in (1..).zip(versions) {
        insert_blob(tx, file.tenant, *blob).await;
        ids.push(insert_version(tx, &file, number, *blob, by).await);
    }
    (file.id, ids)
}

/// Blob `n`, once.
pub(crate) async fn insert_blob(tx: &mut dyn Tx, tenant: TenantId, n: u128) {
    if tx
        .blobs()
        .get(tenant, blob_id(n))
        .await
        .expect("get")
        .is_some()
    {
        return;
    }
    let blob = Blob {
        id: blob_id(n),
        tenant,
        locator: None,
        object_key: format!("t/x/{n}"),
        size: 1,
        refcount: 0,
        wrapped_dek: Some(vec![1]),
        kek_version: KekVersion::FIRST,
        cipher: Cipher::default(),
        segment_size: 65_536,
        confidential: true,
        state: BlobState::Active,
        created_at: AT,
    };
    tx.blobs()
        .insert_or_get(&blob)
        .await
        .expect("insert the blob");
}

/// A drive; returns its root folder (ID `n` times 256).
async fn insert_drive(tx: &mut dyn Tx, tenant: TenantId, n: u128, kind: DriveKind) -> Node {
    let drive = DriveId::from_uuid(id(n));
    let row = Drive {
        id: drive,
        tenant,
        kind,
        name: "Drive".into(),
        slug: DriveSlug::personal(drive),
        root: NodeId::from_uuid(id(n << 8)),
        created_by: user("dave"),
        created_at: AT,
    };
    let inserted = tx.drives().insert_if_absent(&row).await;
    assert!(inserted.expect("insert the drive"));
    let root = tx.tree().get(tenant, row.root).await;
    root.expect("get").expect("the drive's root")
}

async fn insert_node(tx: &mut dyn Tx, place: Place<'_>) -> Node {
    let new = NewNode {
        id: NodeId::from_uuid(id(place.n)),
        kind: place.kind,
        name: node_name(place.name),
        created_by: user("dave"),
        at: AT,
    };
    let limit = rustdrive_domain::tree::DepthLimit::DEFAULT;
    let node = Node::child_of(place.parent, new, limit).expect("a valid child");
    tx.tree().insert(&node).await.expect("insert the node");
    node
}

async fn insert_version(
    tx: &mut dyn Tx,
    file: &Node,
    number: u32,
    blob: u128,
    by: &str,
) -> VersionId {
    let version = VersionId::from_uuid(id((file.id.as_uuid().as_u128() << 8) + u128::from(number)));
    let row = Version {
        id: version,
        tenant: file.tenant,
        node: file.id,
        number,
        blob: blob_id(blob),
        size: 1,
        mime_type: "text/plain".into(),
        label: None,
        keep_forever: false,
        created_by: user(by),
        created_at: AT,
    };
    tx.versions()
        .insert(&row)
        .await
        .expect("insert the version");
    version
}

fn trash_days(days: u32) -> PolicyRules {
    PolicyRules {
        trash: Some(TrashPeriod::Days(days)),
        ..PolicyRules::default()
    }
}

/// The cases, in the order of [`retention_contract_tests!`](crate::retention_contract_tests).
pub mod cases {
    use super::{
        AT, AppError, Deletion, DeletionScope, Duration, ErrorCode, HoldId, HoldTarget, NodeId,
        PageRequest, PolicyRules, PolicyScope, World, blob_id, id, insert_file, trash_days, user,
    };
    use crate::ports::NewPolicyRevision;
    use rustdrive_domain::PolicyId;

    const NONE: [&str; 0] = [];
    const NO_BLOB: [u128; 0] = [];
    const NOW: Duration = Duration::ZERO;

    pub async fn without_holds_nothing_is_preserved(w: &World) {
        assert_eq!(w.active_holds().await, 0, "a new tenant has its row");
        assert_eq!(w.kept_subtrees().await, NONE);
        assert_eq!(w.kept_blobs().await, NO_BLOB);
        for scope in [
            DeletionScope::Subtree(w.team),
            DeletionScope::Versions(&[w.a1, w.a2]),
            DeletionScope::Versions(&[]),
            DeletionScope::Blob(blob_id(1)),
            DeletionScope::Tenant,
        ] {
            assert_eq!(w.kept(scope).await, (false, false), "{scope:?}");
        }
    }

    pub async fn a_folder_hold_covers_everything_below_it(w: &World) {
        w.hold(1, &[HoldTarget::Folder(w.docs)]).await;
        // The folder, what is below it, and the delete of what contains it.
        let kept = ["team", "docs", "a", "sub", "b"];
        assert_eq!(w.kept_subtrees().await, kept);
        assert_eq!(w.kept_blobs().await, [1, 2]);
        for scope in [
            DeletionScope::Versions(&[w.a1]),
            DeletionScope::Versions(&[w.a2]),
            DeletionScope::Tenant,
        ] {
            assert_eq!(w.kept(scope).await, (true, true), "{scope:?}");
        }
        assert_eq!(w.active_holds().await, 1);
    }

    pub async fn a_drive_hold_covers_the_drive(w: &World) {
        w.hold(1, &[HoldTarget::Drive(w.alice_drive)]).await;
        assert_eq!(w.kept_subtrees().await, ["alice's", "p"]);
        assert_eq!(w.kept_blobs().await, [4]);
    }

    pub async fn a_user_hold_covers_their_drive_and_their_versions_anywhere(w: &World) {
        w.hold(1, &[HoldTarget::User(user("alice"))]).await;
        // a.txt has a version of hers; p.txt, which Bob wrote, is in her drive.
        let kept = ["team", "docs", "a", "alice's", "p"];
        assert_eq!(w.kept_subtrees().await, kept);
        // b.txt is Carol's, but shares the blob of Alice's version.
        assert_eq!(w.kept_blobs().await, [1, 4]);
        assert!(w.kept_version(w.a1).await);
        assert!(!w.kept_version(w.a2).await, "Bob's of the same file");
        let both = DeletionScope::Versions(&[w.a2, w.a1]);
        assert!(w.kept(both).await.0);
    }

    pub async fn a_user_without_content_holds_nothing(w: &World) {
        w.hold(1, &[HoldTarget::User(user("nobody"))]).await;
        assert_eq!(w.kept_subtrees().await, NONE);
        assert_eq!(w.kept_blobs().await, NO_BLOB);
        assert_eq!(w.active_holds().await, 1);
    }

    pub async fn a_quarantined_upload_is_not_covered_until_it_passes(w: &World) {
        w.hold(1, &[HoldTarget::Folder(w.sub)]).await;
        w.set_quarantined(w.b, true).await;
        assert_eq!(w.kept_subtrees().await, ["team", "docs", "sub"]);
        assert_eq!(w.kept_blobs().await, NO_BLOB);
        w.set_quarantined(w.b, false).await;
        assert_eq!(w.kept_subtrees().await, ["team", "docs", "sub", "b"]);
        assert_eq!(w.kept_blobs().await, [1]);
    }

    pub async fn new_content_in_a_held_folder_is_covered(w: &World) {
        let targets = [HoldTarget::Folder(w.other), HoldTarget::User(user("erin"))];
        w.hold(1, &targets).await;
        let (other, docs) = (w.node(w.other).await, w.node(w.docs).await);
        let mut tx = w.begin().await;
        let t = tx.as_mut();
        let (placed, _) = insert_file(t, &other, 0x40, &[(3, "carol")]).await;
        let (hers, _) = insert_file(t, &docs, 0x41, &[(2, "erin")]).await;
        let (free, _) = insert_file(t, &docs, 0x42, &[(2, "carol")]).await;
        tx.commit().await.expect("commit");
        for (node, kept) in [(placed, true), (hers, true), (free, false)] {
            assert_eq!(w.kept(DeletionScope::Subtree(node)).await, (kept, kept));
        }
    }

    pub async fn overlapping_holds_protect_until_the_last_is_lifted(w: &World) {
        let file = w.hold(1, &[HoldTarget::File(w.a)]).await;
        let folder = w.hold(2, &[HoldTarget::Folder(w.docs)]).await;
        assert_eq!(w.active_holds().await, 2);

        w.release(folder).await.expect("an active hold");
        assert_eq!(w.active_holds().await, 1);
        assert_eq!(w.kept_subtrees().await, ["team", "docs", "a"]);

        w.release(file).await.expect("an active hold");
        assert_eq!(w.active_holds().await, 0);
        assert_eq!(w.kept_subtrees().await, NONE);
    }

    pub async fn a_lifted_hold_stops_automatic_deletion_only(w: &World) {
        let hold = w.hold(1, &[HoldTarget::Folder(w.docs)]).await;
        let lifted = w.release(hold).await.expect("an active hold");
        let release = lifted.release.clone().expect("its release");
        assert_eq!(release.by, user("admin"));
        assert_eq!(release.reason, "settled");
        assert_eq!(w.release(hold).await, None, "lifted once");
        assert_eq!(w.summary(hold).await.hold, lifted, "still on record");
        for scope in [
            DeletionScope::Subtree(w.docs),
            DeletionScope::Versions(&[w.a1]),
            DeletionScope::Blob(blob_id(1)),
            DeletionScope::Tenant,
        ] {
            assert_eq!(w.kept(scope).await, (false, true), "{scope:?}");
        }
    }

    pub async fn targets_are_added_once(w: &World) {
        let (file, bob) = (HoldTarget::File(w.a), HoldTarget::User(user("bob")));
        let hold = w.hold(1, &[file.clone(), bob.clone()]).await;
        let other = HoldTarget::Folder(w.other);
        let again = [bob, other.clone(), file];
        let added = w.add_targets(hold, &again).await.expect("add");
        assert_eq!(added, std::slice::from_ref(&other));

        let targets = w.targets(hold).await;
        assert_eq!(targets.len(), 3);
        let last = targets.last().expect("three targets");
        assert_eq!(last.target, other, "oldest first");
        let added = (last.derived, last.added_by.clone(), last.added_at);
        assert_eq!(added, (false, Some(user("eve")), AT + Duration::minutes(1)));
        let summary = w.summary(hold).await;
        assert_eq!((summary.targets, summary.derived), (3, 0));
    }

    pub async fn only_an_active_hold_takes_targets(w: &World) {
        let hold = w.hold(1, &[HoldTarget::File(w.a)]).await;
        w.release(hold).await.expect("an active hold");
        for (hold, code) in [
            (hold, ErrorCode::Conflict),
            (HoldId::from_uuid(id(99)), ErrorCode::NotFound),
        ] {
            let refused = w.add_targets(hold, &[HoldTarget::File(w.b)]).await;
            assert_eq!(refused.map_err(|e: AppError| e.code()), Err(code));
        }
    }

    pub async fn holds_are_listed_newest_first(w: &World) {
        let first = w.hold(1, &[HoldTarget::File(w.a)]).await;
        let second = w.hold(2, &[HoldTarget::File(w.a)]).await;
        let third = w.hold(3, &[HoldTarget::File(w.a)]).await;
        w.release(second).await.expect("an active hold");
        assert_eq!(w.holds(false).await, [third, second, first]);
        assert_eq!(w.holds(true).await, [third, first]);

        let taken = w.summary(first).await.hold;
        let mut tx = w.begin().await;
        let refused = tx.legal_holds().insert(&taken).await;
        assert_eq!(refused.map_err(|e| e.code()), Err(ErrorCode::Conflict));
    }

    pub async fn a_node_leaving_a_held_folder_stays_held(w: &World) {
        let (docs, sub) = (HoldTarget::Folder(w.docs), HoldTarget::Folder(w.sub));
        let hold = w.hold(1, std::slice::from_ref(&docs)).await;
        // This one covers the new place too, and the third names the folder itself.
        let drive = w.hold(2, &[HoldTarget::Drive(w.team)]).await;
        let both = w.hold(3, &[docs, sub.clone()]).await;
        assert_eq!(w.relocate(w.sub, w.other).await, [hold]);
        for hold in [drive, both] {
            w.release(hold).await.expect("an active hold");
        }
        let kept = ["team", "docs", "a", "sub", "b", "other"];
        assert_eq!(w.kept_subtrees().await, kept);

        let summary = w.summary(hold).await;
        assert_eq!((summary.targets, summary.derived), (1, 1));
        let targets = w.targets(hold).await;
        let derived = targets.iter().find(|t| t.derived).expect("derived");
        let expected = (sub, Some(user("dave")));
        assert_eq!((derived.target.clone(), derived.added_by.clone()), expected);
    }

    pub async fn a_move_within_the_held_folder_adds_no_target(w: &World) {
        let hold = w.hold(1, &[HoldTarget::Folder(w.docs)]).await;
        let kept = ["team", "docs", "a", "sub", "b", "c"];
        for (node, parent, followed, why) in [
            (w.a, w.sub, vec![], "inside"),
            (w.c, w.docs, vec![], "entering covers it"),
            (w.a, w.other, vec![hold], "leaving from deeper inside"),
            (w.a, w.docs, vec![], "back inside"),
            (w.a, w.other, vec![], "already a target"),
            (w.a, w.docs, vec![], "back again"),
        ] {
            assert_eq!(w.relocate(node, parent).await, followed, "{why}");
        }
        assert_eq!(w.kept_subtrees().await, kept);
    }

    pub async fn a_node_leaving_a_folder_in_its_release_grace_keeps_the_grace(w: &World) {
        let hold = w.hold(1, &[HoldTarget::Folder(w.docs)]).await;
        w.release(hold).await.expect("an active hold");
        assert_eq!(w.relocate(w.a, w.other).await, [hold]);
        assert_eq!(w.kept(DeletionScope::Subtree(w.a)).await, (false, true));
    }

    /// A delete in parts stopped inside `docs/sub`: the folders at, above and below it lost
    /// something, a file that is still there did not.
    pub async fn a_delete_in_parts_shows_on_the_nodes_it_touched(w: &World) {
        let mut tx = w.begin().await;
        let trash = rustdrive_domain::Trash {
            at: AT,
            by: user("alice"),
            root: w.sub,
        };
        let tree = tx.tree();
        tree.trash_subtree(w.tenant, w.sub, &trash)
            .await
            .expect("trash");
        tree.mark_purging(w.tenant, w.sub).await.expect("mark");
        let nodes = [w.team, w.docs, w.a, w.sub, w.b, w.other, w.alice_drive];
        let mut partly = tx
            .legal_holds()
            .partly_deleted(w.tenant, &nodes)
            .await
            .expect("partly deleted");
        partly.sort();
        let mut expected = vec![w.team, w.docs, w.sub];
        expected.sort();
        assert_eq!(partly, expected);
        let other = rustdrive_domain::TenantId::from_uuid(super::id(0x7F));
        let foreign = tx.legal_holds().partly_deleted(other, &nodes).await;
        assert_eq!(foreign.expect("partly deleted"), vec![]);
    }

    pub async fn another_tenants_holds_do_not_count(w: &World) {
        let theirs = w.second_tenant().await;
        w.hold(1, &[HoldTarget::Folder(w.docs)]).await;
        let mut tx = w.begin().await;
        let row = tx.retention().lock_exclusive(theirs).await.expect("lock");
        assert!(!row.in_use());
        for scope in [DeletionScope::Subtree(w.docs), DeletionScope::Tenant] {
            let preserved = tx
                .retention()
                .is_preserved(theirs, scope, Deletion::Automatic)
                .await;
            assert!(!preserved.expect("is_preserved"), "{scope:?}");
        }
    }

    pub async fn another_tenant_reaches_no_hold(w: &World) {
        let theirs = w.second_tenant().await;
        let hold = w.hold(1, &[HoldTarget::Folder(w.docs)]).await;
        let mut tx = w.begin().await;
        let holds = tx.legal_holds();
        let seen = holds.get(theirs, hold).await.expect("get");
        assert_eq!(seen, None);
        let page = PageRequest::first(10);
        let listed = holds.list(theirs, false, &page).await.expect("list");
        assert_eq!(listed.items, []);
        let released = holds.release(theirs, hold, &user("eve"), "x").await;
        assert_eq!(released.expect("release"), None);
    }

    /// The tenant keeps trash 60 days, `docs` 365, and `sub` sets another rule only.
    async fn three_policies(w: &World) -> [PolicyScope; 3] {
        let (docs, sub) = (PolicyScope::Folder(w.docs), PolicyScope::Folder(w.sub));
        let versions = PolicyRules {
            version_keep_last: Some(5),
            ..PolicyRules::default()
        };
        w.set_policy(1, PolicyScope::Tenant, trash_days(60), AT, NOW)
            .await;
        w.set_policy(2, docs, trash_days(365), AT, NOW).await;
        w.set_policy(3, sub, versions, AT, NOW).await;
        [PolicyScope::Tenant, docs, sub]
    }

    pub async fn policies_resolve_along_the_folders(w: &World) {
        assert_eq!(w.trash_days(w.b, AT).await, 30, "no policy");
        let [tenant, docs, sub] = three_policies(w).await;
        for (node, days) in [(w.b, 365), (w.a, 365), (w.c, 60), (w.p, 60)] {
            assert_eq!(w.trash_days(node, AT).await, days);
        }
        let listed: Vec<PolicyScope> = w.policies(AT).await.iter().map(|p| p.scope).collect();
        assert_eq!(listed, [tenant, docs, sub]);
        let mut tx = w.begin().await;
        let chain = tx.retention().policy_chain(w.tenant, w.b, AT).await;
        let chain: Vec<PolicyScope> = chain.expect("chain").iter().map(|s| s.scope).collect();
        assert_eq!(chain, [sub, docs, tenant], "nearest first");
    }

    pub async fn a_policy_without_rules_removes_it(w: &World) {
        let [_, docs, _] = three_policies(w).await;
        let later = AT + Duration::hours(1);
        let none = PolicyRules::default();
        let removed = w.set_policy(4, docs, none, later, NOW).await;
        assert_eq!(removed.revision, 2);
        assert_eq!(w.trash_days(w.b, later).await, 60);
        assert_eq!(w.trash_days(w.b, AT).await, 365, "before");
        assert_eq!(w.policy(docs, later).await.in_force, Some(removed));
    }

    pub async fn a_pending_policy_waits_for_its_time(w: &World) {
        let (scope, delay) = (PolicyScope::Tenant, Duration::hours(72));
        let first = w.set_policy(1, scope, trash_days(60), AT, NOW).await;
        let pending = w.set_policy(2, scope, trash_days(7), AT, delay).await;
        assert_eq!((first.revision, pending.revision), (1, 2));
        let policy = w.policy(scope, AT).await;
        assert_eq!(policy.in_force, Some(first));
        assert_eq!(policy.pending, Some(pending.clone()));
        assert_eq!(w.policies(AT).await, [policy]);

        let due = AT + delay;
        assert_eq!(w.trash_days(w.a, due - Duration::seconds(1)).await, 60);
        assert_eq!(w.trash_days(w.a, due).await, 7);
        let policy = w.policy(scope, due).await;
        assert_eq!((policy.in_force, policy.pending), (Some(pending), None));
    }

    pub async fn a_pending_policy_is_cancelled_or_replaced(w: &World) {
        let (scope, delay) = (PolicyScope::Tenant, Duration::hours(72));
        w.set_policy(1, scope, trash_days(60), AT, NOW).await;
        w.set_policy(2, scope, trash_days(7), AT, delay).await;
        // Replaced before its time: it never applies, also not once its time comes.
        let soon = AT + Duration::hours(1);
        w.set_policy(3, scope, trash_days(90), soon, NOW).await;
        assert_eq!(w.trash_days(w.a, AT + delay).await, 90);

        let fourth = w.set_policy(4, scope, trash_days(1), soon, delay).await;
        assert_eq!(w.cancel_pending(scope, soon).await, Some(fourth));
        assert_eq!(w.cancel_pending(scope, soon).await, None, "nothing waits");
        assert_eq!(w.trash_days(w.a, soon + delay).await, 90);
        let in_force = w.policy(scope, soon).await.in_force;
        assert_eq!(in_force.map(|r| r.revision), Some(3));
    }

    pub async fn policies_name_only_the_tenants_folders(w: &World) {
        let theirs = w.second_tenant().await;
        for (tenant, node) in [(theirs, w.docs), (w.tenant, NodeId::from_uuid(id(0xDEAD)))] {
            let mut tx = w.begin().await;
            let new = NewPolicyRevision {
                id: PolicyId::from_uuid(id(1)),
                tenant,
                scope: PolicyScope::Folder(node),
                rules: trash_days(1),
                effective_at: AT,
                created_by: user("eve"),
                created_at: AT,
            };
            let refused = tx.retention().add_policy(&new).await;
            assert_eq!(refused.map_err(|e| e.code()), Err(ErrorCode::NotFound));
        }
    }

    pub async fn a_folders_policy_goes_with_the_folder(w: &World) {
        let scope = PolicyScope::Folder(w.other);
        w.set_policy(1, scope, trash_days(9), AT, NOW).await;
        assert_eq!(w.policies(AT).await.len(), 1);
        let mut tx = w.begin().await;
        let gone = tx.tree().delete_subtree(w.tenant, w.other).await;
        assert_eq!(gone.expect("delete").len(), 2);
        tx.commit().await.expect("commit");
        assert_eq!(w.policies(AT).await, []);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rustdrive_domain::{Deletion, HoldTarget, RELEASE_GRACE};

    use super::World;
    use crate::fakes::{FakeClock, FakeUnitOfWork};
    use crate::ports::{Clock, DeletionScope};
    use crate::uow::UnitOfWork;

    fn fake() -> (Arc<FakeUnitOfWork>, Arc<FakeClock>) {
        let clock = Arc::new(FakeClock::default());
        (Arc::new(FakeUnitOfWork::new(clock.clone())), clock)
    }

    crate::retention_contract_tests!(async {
        let (uow, clock) = fake();
        Some((uow as Arc<dyn UnitOfWork>, clock))
    });

    /// The same on `PostgreSQL`, by moving the release back (`postgres/tests/retention.rs`).
    #[tokio::test]
    async fn the_release_grace_ends_after_seven_days() {
        let (uow, clock) = fake();
        let w = World::seed(uow).await;
        let hold = w.hold(1, &[HoldTarget::File(w.a)]).await;
        w.release(hold).await.unwrap();
        for (ahead, kept) in [
            (
                RELEASE_GRACE
                    .checked_sub(std::time::Duration::from_secs(1))
                    .unwrap(),
                true,
            ),
            (std::time::Duration::from_secs(1), false),
        ] {
            clock.advance(ahead);
            let mut tx = w.begin().await;
            let scope = DeletionScope::Subtree(w.a);
            let preserved = tx
                .retention()
                .is_preserved(w.tenant, scope, Deletion::Automatic)
                .await
                .unwrap();
            assert_eq!(preserved, kept, "{}", clock.now());
        }
    }
}
