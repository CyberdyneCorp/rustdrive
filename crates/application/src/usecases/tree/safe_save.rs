//! The WebDAV safe-save merge (change `dav-safe-save-identity`).
//!
//! Apps that save safely over WebDAV (macOS `TextEdit` and anything else using Apple's safe
//! save) never write over the original `N`. They write the new content to a new file, rename
//! the original to a backup name, move the new file to `N` and delete the backup. Each request
//! is right on its own, but the saved file ends up a new node, and the original, with its ID,
//! versions and everything attached to it, goes to the trash.
//!
//! [`merge_safe_save`] runs when a WebDAV DELETE is about to trash a file `B` (the backup).
//! It reads the durable event log, so it works whichever nodes served the requests, and
//! merges only when, within the window:
//!
//! 1. `B`'s last placement change was a rename by the caller, in its folder, from `N`;
//! 2. `B`'s folder now holds a live file `A` named `N`, whose last placement change came after
//!    that rename and was its creation there, or a move or rename into it, by the caller;
//! 3. `A` carries nothing of its own that the merge would lose (grants, share links, comments,
//!    annotations, labels, metadata documents, stars, IPFS pins, Arweave archives, version
//!    labels or keep-forever versions, a WebDAV lock), no one else's lock covers `A` or `B`,
//!    the caller may write both, and `A`'s content may become `B`'s (an active blob, and one
//!    stored with a random key when `B` is below a confidential folder);
//! 4. neither file is kept by a legal hold or a minimum retention (retention R8): the merge
//!    deletes `A` for good, and nobody asked for that, so a hold lifted less than 7 days ago
//!    counts too.
//!
//! The merge is one transaction: `A`'s current version becomes `B`'s next version, sharing
//! its blob (one more reference, as a version restore does); `A` is deleted for good, with its
//! versions, releasing their references; `B` takes the name `N` back. It records
//! `file.deleted` for `A` (`reason: dav_safe_save`), then `version.created` and
//! `file.renamed` for `B`. Anything that does not hold means no merge: the DELETE trashes `B`
//! as before.

use std::time::Duration;

use rustdrive_domain::{
    Access, BlobState, Deletion, Event, EventKind, EventSeq, NewEvent, Node, NodeId, NodeKind,
    NodeName, Scope, TenantId, Timestamp, Version, VersionId,
};

use super::parts::remove_part;
use super::{ensure_name_free, lock_node};
use crate::content::{Charge, reference_version};
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::ports::DeletionScope;
use crate::ports::annotation_repo::AnnotationFilter;
use crate::ports::page::PageRequest;
use crate::quota::Meter;
use crate::retention::{DeletionLock, lock_deletions};
use crate::uow::Tx;
use crate::usecases::upload::below_confidential_folder;
use crate::usecases::{Services, locks};

/// The events that place a node: its creation, a move, a rename, a restore from the trash.
const PLACEMENT: &[EventKind] = &[
    EventKind::FileCreated,
    EventKind::FileMoved,
    EventKind::FileRenamed,
    EventKind::FileRestored,
];

/// More versions than this and the saved file is not a fresh safe save: no merge.
const MAX_SAVED_VERSIONS: u16 = 100;

/// The `reason` of the saved file's `file.deleted`.
pub const REASON: &str = "dav_safe_save";

/// A backup and the file saved in its place, as the event log shows them.
struct Candidate {
    backup: Node,
    /// The backup's name before it was renamed away, now the saved file's.
    name: NodeName,
    saved: NodeId,
}

/// Merges the file saved in place of `backup` into `backup`, as described in the module, and
/// returns whether it did. `false` (nothing written) when `window` is zero, `backup` is no
/// file, or any condition does not hold: the caller then trashes `backup` as usual.
///
/// The caller has authorized write access to `backup` for the DELETE.
pub async fn merge_safe_save(
    s: &Services,
    ctx: &RequestContext,
    backup: &Node,
    window: Duration,
) -> Result<bool, AppError> {
    if window.is_zero() || backup.kind != NodeKind::File || backup.is_trashed() {
        return Ok(false);
    }
    ctx.require_scope(Scope::Write)?;
    let Some(candidate) = find(s, ctx, backup, window).await? else {
        return Ok(false);
    };
    if !may_write(s, ctx, backup.id).await? || !may_write(s, ctx, candidate.saved).await? {
        return Ok(false);
    }
    let mut tx = s.uow.begin().await?;
    if merge(tx.as_mut(), s, ctx, &candidate).await? {
        tx.commit().await?;
        return Ok(true);
    }
    tx.rollback().await?;
    Ok(false)
}

/// Whether the caller may write `node`. No `authz.denied` is recorded: a merge the caller may
/// not make is simply not made.
async fn may_write(s: &Services, ctx: &RequestContext, node: NodeId) -> Result<bool, AppError> {
    let access = s.authz.node_access(ctx, node).await?;
    Ok(access.is_some_and(|a| a.allows(Access::Write)))
}

/// The candidate the event log shows for `backup`, if any.
async fn find(
    s: &Services,
    ctx: &RequestContext,
    backup: &Node,
    window: Duration,
) -> Result<Option<Candidate>, AppError> {
    let Some(parent) = backup.parent else {
        return Ok(None);
    };
    let since = s.clock.now() - window;
    let mut tx = s.uow.begin().await?;
    let found = find_in(tx.as_mut(), ctx, backup, parent, since).await;
    tx.rollback().await?;
    found
}

async fn find_in(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    backup: &Node,
    parent: NodeId,
    since: Timestamp,
) -> Result<Option<Candidate>, AppError> {
    let Some((name, renamed)) = renamed_from(tx, ctx, backup, since).await? else {
        return Ok(None);
    };
    let Some(saved) = tx.tree().find_child(ctx.tenant, parent, &name).await? else {
        return Ok(None);
    };
    let fits = saved.kind == NodeKind::File && saved.id != backup.id;
    let arrived = last_placement(tx, ctx.tenant, saved.id, since)
        .await?
        .is_some_and(|e| e.seq > renamed && e.kind != EventKind::FileRestored && by(ctx, &e));
    Ok((fits && arrived).then(|| Candidate {
        backup: backup.clone(),
        name,
        saved: saved.id,
    }))
}

/// The name `backup` had before its last placement change, with that change's position, when
/// the change was the caller's rename to its current name within the window.
async fn renamed_from(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    backup: &Node,
    since: Timestamp,
) -> Result<Option<(NodeName, EventSeq)>, AppError> {
    let Some(event) = last_placement(tx, ctx.tenant, backup.id, since).await? else {
        return Ok(None);
    };
    if event.kind != EventKind::FileRenamed || !by(ctx, &event) {
        return Ok(None);
    }
    let name = |side: &str| -> Option<&str> { event.payload.get("name")?.get(side)?.as_str() };
    if name("new") != Some(backup.name.as_str()) {
        return Ok(None);
    }
    let old = name("old").and_then(|old| NodeName::parse(old).ok());
    Ok(old.map(|old| (old, event.seq)))
}

async fn last_placement(
    tx: &mut dyn Tx,
    tenant: TenantId,
    node: NodeId,
    since: Timestamp,
) -> Result<Option<Event>, AppError> {
    let mut events = tx
        .event_reader()
        .recent_for_node(tenant, node, PLACEMENT, since)
        .await?;
    Ok(events.pop())
}

fn by(ctx: &RequestContext, event: &Event) -> bool {
    event.actor.as_ref() == Some(&ctx.subject)
}

/// Locks both files, checks again that the merge may happen and makes it. `false` when it may
/// not; the caller rolls back.
async fn merge(
    tx: &mut dyn Tx,
    s: &Services,
    ctx: &RequestContext,
    candidate: &Candidate,
) -> Result<bool, AppError> {
    let lock = lock_deletions(tx, ctx.tenant).await?;
    let (backup, saved) = lock_both(tx, ctx.tenant, candidate).await?;
    if !still_in_place(candidate, &backup, &saved) || kept(tx, &lock, &backup, &saved).await? {
        return Ok(false);
    }
    let Some(content) = movable_content(tx, &backup, &saved).await? else {
        return Ok(false);
    };
    let at = s.clock.now();
    if attached(tx, ctx.tenant, saved.id).await? || locked(tx, ctx, &backup, &saved, at).await? {
        return Ok(false);
    }
    apply(tx, s, ctx, (backup, saved), content).await?;
    Ok(true)
}

/// Both rows, locked in ID order, so two merges cannot deadlock.
async fn lock_both(
    tx: &mut dyn Tx,
    tenant: TenantId,
    candidate: &Candidate,
) -> Result<(Node, Node), AppError> {
    let (backup, saved) = (candidate.backup.id, candidate.saved);
    if backup < saved {
        let backup = lock_node(tx, tenant, backup).await?;
        Ok((backup, lock_node(tx, tenant, saved).await?))
    } else {
        let saved = lock_node(tx, tenant, saved).await?;
        Ok((lock_node(tx, tenant, backup).await?, saved))
    }
}

/// Neither file moved, was renamed or trashed since the event log was read.
fn still_in_place(candidate: &Candidate, backup: &Node, saved: &Node) -> bool {
    let live_file = |n: &Node| n.kind == NodeKind::File && !n.is_trashed();
    live_file(backup)
        && live_file(saved)
        && backup.parent == candidate.backup.parent
        && backup.name == candidate.backup.name
        && saved.parent == backup.parent
        && saved.name == candidate.name
}

/// Whether either file must be kept. The database's triggers would not stop the merge of a kept
/// backup, which loses no row of it, and a reassigned version escapes them; this check is what
/// keeps the files apart.
async fn kept(
    tx: &mut dyn Tx,
    lock: &DeletionLock,
    backup: &Node,
    saved: &Node,
) -> Result<bool, AppError> {
    for node in [backup, saved] {
        let file = DeletionScope::Subtree(node.id);
        if lock.is_preserved(tx, file, Deletion::Automatic).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The saved file's current version, when it may become the backup's: no version of the saved
/// file is labelled or kept forever (they are deleted), its blob is active, and below a
/// confidential folder it was stored with a random key, as an upload there would be.
async fn movable_content(
    tx: &mut dyn Tx,
    backup: &Node,
    saved: &Node,
) -> Result<Option<Version>, AppError> {
    let tenant = saved.tenant;
    let versions = tx
        .version_history()
        .list(tenant, saved.id, &PageRequest::first(MAX_SAVED_VERSIONS))
        .await?;
    let kept = versions
        .items
        .iter()
        .any(|v| v.label.is_some() || v.keep_forever);
    let current = versions
        .items
        .into_iter()
        .find(|v| Some(v.id) == saved.current_version);
    let Some(current) = current.filter(|_| !kept && versions.next.is_none()) else {
        return Ok(None);
    };
    let Some(blob) = tx.blobs().get(tenant, current.blob).await? else {
        return Ok(None);
    };
    let confidential = below_confidential_folder(tx.tree(), tenant, backup.id).await?;
    let usable = blob.state == BlobState::Active && !(confidential && blob.locator.is_some());
    Ok(usable.then_some(current))
}

/// Whether anything is attached to `node` by its ID, which deleting it would lose.
async fn attached(tx: &mut dyn Tx, tenant: TenantId, node: NodeId) -> Result<bool, AppError> {
    let one = PageRequest::first(1);
    if !tx
        .permissions()
        .list_for_nodes(tenant, &[node])
        .await?
        .is_empty()
        || !tx
            .share_links()
            .list_for_node(tenant, node, &one)
            .await?
            .items
            .is_empty()
        || tx.stars().starred_by_anyone(tenant, node).await?
    {
        return Ok(true);
    }
    let filter = AnnotationFilter::default();
    if !tx
        .comments()
        .list_threads(tenant, node, None, &one)
        .await?
        .items
        .is_empty()
        || !tx
            .annotations()
            .list(tenant, node, filter, &one)
            .await?
            .items
            .is_empty()
        || tx
            .labels()
            .labels_of(tenant, &[node])
            .await?
            .contains_key(&node)
        || !tx.metadata().list(tenant, node).await?.is_empty()
    {
        return Ok(true);
    }
    Ok(!tx.ipfs_pins().for_file(tenant, node).await?.is_empty()
        || !tx
            .arweave_archives()
            .for_file(tenant, node)
            .await?
            .is_empty())
}

/// Whether a WebDAV lock stands in the way: any lock on the saved file itself (deleting it
/// would drop the lock), or someone else's lock that a rename of the backup, a new version of
/// it or the removal of the saved file must pass.
async fn locked(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    backup: &Node,
    saved: &Node,
    at: Timestamp,
) -> Result<bool, AppError> {
    let own = tx.dav_locks().covering(ctx.tenant, saved.id, at).await?;
    if own.iter().any(|lock| lock.node == saved.id) {
        return Ok(true);
    }
    for node in [saved, backup] {
        match locks::ensure_detachable(tx, ctx, node, at).await {
            Ok(()) => {}
            Err(err) if err.code() == ErrorCode::Locked => return Ok(true),
            Err(err) => return Err(err),
        }
    }
    Ok(false)
}

/// The merge itself, events last.
async fn apply(
    tx: &mut dyn Tx,
    s: &Services,
    ctx: &RequestContext,
    (mut backup, saved): (Node, Node),
    content: Version,
) -> Result<(), AppError> {
    let tenant = ctx.tenant;
    let now = s.clock.now();
    let version = Version {
        id: VersionId::from_uuid(s.ids.next()),
        node: backup.id,
        number: tx.versions().next_number(tenant, backup.id).await?,
        label: None,
        keep_forever: false,
        created_by: ctx.subject.clone(),
        created_at: now,
        ..content
    };
    tx.versions().insert(&version).await?;
    // Never refused (Q16): the saved file's versions it deletes include the content it adds.
    // Their release moves no level; the merge's net change does, once, with the charge.
    let removed = remove_part(tx, Meter::counters_only(now), tenant, saved.id, 1).await?;
    let meter = Meter::new(&s.settings.quotas.levels, Some(&ctx.subject), now);
    reference_version(tx, meter, &version, Charge::Unchecked).await?;
    if !removed.done {
        return Err(AppError::internal(
            "a saved file was not deleted in one part",
        ));
    }
    let backup_name = std::mem::replace(&mut backup.name, saved.name.clone());
    if let Some(parent) = backup.parent {
        ensure_name_free(tx, tenant, parent, &backup.name, Some(backup.id)).await?;
    }
    backup.current_version = Some(version.id);
    backup.size = version.size;
    backup.mime_type = Some(version.mime_type.clone());
    backup.touch(now);
    tx.tree().update(&backup).await?;
    let actor = Some(ctx.subject.clone());
    let deleted = NewEvent::new(tenant, EventKind::FileDeleted, actor.clone())
        .node(&saved)
        .field("name", saved.name.as_str())
        .field("nodes", removed.removed)
        .field("reason", REASON)
        .field("merged_into", backup.id.to_string());
    let created = NewEvent::new(tenant, EventKind::VersionCreated, actor.clone())
        .node(&backup)
        .field("version", version.id.to_string())
        .field("number", version.number)
        .field("size", version.size)
        .field("mime_type", version.mime_type.as_str())
        .field("merged_from", saved.id.to_string());
    let renamed = NewEvent::new(tenant, EventKind::FileRenamed, actor)
        .node(&backup)
        .change("name", backup_name.as_str(), backup.name.as_str());
    for event in [deleted, created, renamed] {
        tx.events().append(&event).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{DavLock, LockDepth, LockScope, LockToken, SubjectId};

    use super::super::testing::{folder, stored};
    use super::super::{UpdateNode, update_node};
    use super::*;
    use crate::fakes::FakeWorld;
    use crate::ports::{Clock, IdGen};
    use crate::uow::UnitOfWork;
    use crate::usecases::upload::testing::{provision_keys, upload_bytes};

    const WINDOW: Duration = Duration::from_secs(30);

    /// A safe save of `Acme/a.md` up to the DELETE of the backup `a.md.bak`, by alice.
    struct Save {
        world: FakeWorld,
        folder: Node,
        backup: Node,
        saved: Node,
    }

    async fn save(confidential: bool) -> Save {
        let world = FakeWorld::new();
        provision_keys(&world).await;
        let ctx = world.ctx("alice");
        let (_, root) = world.personal_drive("alice").await;
        let acme = folder(&world, "alice", root.id, "Acme").await;
        let original = upload_bytes(&world, &ctx, acme.id, "a.md", b"original").await;
        if confidential {
            crate::usecases::upload::set_confidential(&world.services, &ctx, acme.id, true)
                .await
                .unwrap();
        }
        let temp = folder(&world, "alice", acme.id, "a.md.sb-temp").await;
        let saved = upload_bytes(&world, &ctx, temp.id, "a.md", b"saved").await;
        patch(&world, original.node.id, |cmd| {
            cmd.name = Some("a.md.bak".into());
        })
        .await;
        patch(&world, saved.node.id, |cmd| cmd.parent = Some(acme.id)).await;
        Save {
            backup: stored(&world, original.node.id).await.unwrap(),
            saved: stored(&world, saved.node.id).await.unwrap(),
            folder: acme,
            world,
        }
    }

    async fn patch(world: &FakeWorld, id: NodeId, edit: impl FnOnce(&mut UpdateNode)) {
        let mut cmd = UpdateNode::new(id);
        edit(&mut cmd);
        update_node(&world.services, &world.ctx("alice"), cmd, |_| Ok(()))
            .await
            .unwrap();
    }

    async fn merge_now(save: &Save) -> bool {
        let ctx = save.world.ctx("alice");
        merge_safe_save(&save.world.services, &ctx, &save.backup, WINDOW)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn the_merge_shares_the_blob_keeps_reference_counts_and_records_three_events() {
        let save = save(false).await;
        let saved_blob = save.world.uow.state().await.versions.versions
            [&save.saved.current_version.unwrap()]
            .blob;

        assert!(merge_now(&save).await);

        let backup = stored(&save.world, save.backup.id).await.unwrap();
        assert_eq!(backup.name.as_str(), "a.md");
        assert_eq!(backup.parent, Some(save.folder.id));
        assert!(stored(&save.world, save.saved.id).await.is_none());
        let state = save.world.uow.state().await;
        let current = &state.versions.versions[&backup.current_version.unwrap()];
        assert_eq!((current.number, current.blob), (2, saved_blob));
        assert_eq!(backup.size, current.size);
        for (id, blob) in &state.blobs.blobs {
            let refs = state.versions.versions.values().filter(|v| v.blob == *id);
            assert_eq!(blob.refcount, refs.count() as u64, "refcount of {id:?}");
        }
        let last: Vec<EventKind> = state
            .events
            .events
            .iter()
            .rev()
            .take(3)
            .map(|e| e.kind)
            .collect();
        assert_eq!(
            last,
            [
                EventKind::FileRenamed,
                EventKind::VersionCreated,
                EventKind::FileDeleted
            ]
        );
        let deleted = state.events.events.iter().rev().nth(2).unwrap();
        assert!(deleted.audited);
        assert_eq!(deleted.payload["merged_into"], save.backup.id.to_string());
    }

    #[tokio::test]
    async fn the_merge_is_never_refused_at_the_limit_and_keeps_the_counters_exact() {
        use crate::quota::tests::support::{limit, stored_sum, tenant_bytes};
        let save = save(false).await;
        let tenant = save.world.tenant();
        let (used, _) = tenant_bytes(&save.world, tenant).await;
        limit(&save.world, tenant, used).await;

        assert!(merge_now(&save).await);

        let (after, reserved) = tenant_bytes(&save.world, tenant).await;
        assert_eq!(after, stored_sum(&save.world, tenant).await);
        assert_eq!(reserved, 0);
    }

    #[tokio::test]
    async fn a_star_of_anyone_on_the_saved_file_blocks_the_merge() {
        let save = save(false).await;
        let mut tx = save.world.uow.begin().await.unwrap();
        let bob = SubjectId::new("bob");
        tx.stars()
            .set(save.world.tenant(), &bob, save.saved.id, true)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        assert!(!merge_now(&save).await);
        assert!(stored(&save.world, save.saved.id).await.is_some());
    }

    #[tokio::test]
    async fn a_kept_version_of_the_saved_file_blocks_the_merge() {
        let save = save(false).await;
        let shared = save.world.uow.shared_state();
        let mut state = shared.lock().await;
        let version = state
            .versions
            .versions
            .get_mut(&save.saved.current_version.unwrap())
            .unwrap();
        version.keep_forever = true;
        drop(state);

        assert!(!merge_now(&save).await);
    }

    /// P4 (retention R8): whichever file is held, they stay two files and the backup is trashed.
    /// The merge of a held backup would pass the database's triggers: no row of it goes.
    #[tokio::test]
    async fn a_hold_on_either_file_or_their_folder_blocks_the_merge() {
        use crate::usecases::legal_holds::{HoldOn, PlaceHold, place_hold};
        for held in [
            |save: &Save| save.backup.id,
            |save: &Save| save.saved.id,
            |save: &Save| save.folder.id,
        ] {
            let save = save(false).await;
            let admin = save.world.admin_ctx("counsel");
            let cmd = PlaceHold {
                name: "Case 7".into(),
                reason: "litigation".into(),
                targets: vec![HoldOn::Node(held(&save))],
            };
            place_hold(&save.world.services, &admin, cmd).await.unwrap();

            assert!(!merge_now(&save).await);

            let saved = stored(&save.world, save.saved.id).await.unwrap();
            assert_eq!(saved, save.saved);
            assert_eq!(stored(&save.world, save.backup.id).await, Some(save.backup));
        }
    }

    #[tokio::test]
    async fn a_lock_on_the_saved_file_even_the_callers_blocks_the_merge() {
        let save = save(false).await;
        let lock = DavLock {
            tenant: save.world.tenant(),
            token: LockToken::new(save.world.ids.next()),
            node: save.saved.id,
            owner: SubjectId::new("alice"),
            owner_info: None,
            scope: LockScope::Exclusive,
            depth: LockDepth::Zero,
            expires_at: save.world.clock.now() + time::Duration::hours(1),
        };
        let mut tx = save.world.uow.begin().await.unwrap();
        tx.dav_locks().insert(&lock).await.unwrap();
        tx.commit().await.unwrap();

        assert!(!merge_now(&save).await);
    }

    #[tokio::test]
    async fn below_a_confidential_folder_only_content_stored_with_a_random_key_merges() {
        let save = save(true).await;
        assert!(
            merge_now(&save).await,
            "uploaded below the confidential folder"
        );

        let save = save_then_mark_confidential().await;
        assert!(
            !merge_now(&save).await,
            "a deduplicated blob would land in it"
        );
    }

    async fn save_then_mark_confidential() -> Save {
        let save = save(false).await;
        let ctx = save.world.ctx("alice");
        crate::usecases::upload::set_confidential(&save.world.services, &ctx, save.folder.id, true)
            .await
            .unwrap();
        save
    }

    #[tokio::test]
    async fn a_later_rename_of_the_backup_or_another_callers_delete_is_no_safe_save() {
        let save = save(false).await;
        let ctx = save.world.ctx("bob");
        let s = &save.world.services;
        assert!(
            !merge_safe_save(s, &ctx, &save.backup, WINDOW)
                .await
                .unwrap()
        );

        patch(&save.world, save.backup.id, |cmd| {
            cmd.name = Some("a.md.old".into());
        })
        .await;
        let backup = stored(&save.world, save.backup.id).await.unwrap();
        let ctx = save.world.ctx("alice");
        assert!(!merge_safe_save(s, &ctx, &backup, WINDOW).await.unwrap());
    }
}
