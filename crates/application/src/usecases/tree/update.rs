//! Rename, move, describe, mark confidential and star: `PATCH /v1/files/{id}`.

use rustdrive_domain::{
    Access, DomainError, EventKind, NewEvent, Node, NodeId, NodeName, Placement, Scope, Timestamp,
};

use super::{NodeView, description, ensure_name_free, lock_node, reload, view};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::outbox::tuples::{enqueue, reparent};
use crate::outbox::undo::MoveBack;
use crate::ports::OutboxId;
use crate::retention::{DeletionLock, Mover, lock_deletions, move_subtree};
use crate::uow::Tx;
use crate::usecases::{Services, access, locks};

/// Changes to one node. `None` leaves a property unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateNode {
    pub id: NodeId,
    pub name: Option<String>,
    /// New parent folder in the same drive.
    pub parent: Option<NodeId>,
    /// An empty string clears the description.
    pub description: Option<String>,
    /// Folders only; needs manage access.
    pub confidential: Option<bool>,
    /// The caller's own star; needs only read access.
    pub starred: Option<bool>,
}

impl UpdateNode {
    /// No change to `id` yet.
    pub fn new(id: NodeId) -> Self {
        Self {
            id,
            name: None,
            parent: None,
            description: None,
            confidential: None,
            starred: None,
        }
    }

    /// The access the changes need: manage for the confidential flag, write for the node's
    /// own state, read for a star alone.
    fn needed(&self) -> Access {
        if self.confidential.is_some() {
            Access::Manage
        } else if self.name.is_some() || self.parent.is_some() || self.description.is_some() {
            Access::Write
        } else {
            Access::Read
        }
    }
}

/// The parsed edit of a node's own state.
struct Edit {
    name: Option<NodeName>,
    parent: Option<NodeId>,
    /// The new description; an empty one clears it.
    description: Option<String>,
    confidential: Option<bool>,
}

impl Edit {
    fn parse(cmd: &UpdateNode) -> Result<Self, AppError> {
        Ok(Self {
            name: cmd.name.clone().map(NodeName::parse).transpose()?,
            parent: cmd.parent,
            description: match &cmd.description {
                Some(text) => Some(description(Some(text.clone()))?.unwrap_or_default()),
                None => None,
            },
            confidential: cmd.confidential,
        })
    }

    fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.parent.is_none()
            && self.description.is_none()
            && self.confidential.is_none()
    }
}

/// Applies `cmd` in one transaction and records one event for the node's own change
/// (`file.moved`, else `file.renamed`, else `file.updated`) and one for the star
/// (`file.starred` / `file.unstarred`). Nothing that did not change is recorded.
///
/// `precondition` sees the locked node before anything changes (the HTTP layer's `If-Match`).
/// Fails with `name_conflict`, `cycle`, `depth_limit`, `invalid_request` (a move across drives,
/// a confidential file, a change to a drive root), or `conflict` for a trashed node.
pub async fn update_node<F>(
    s: &Services,
    ctx: &RequestContext,
    cmd: UpdateNode,
    precondition: F,
) -> Result<NodeView, AppError>
where
    F: Fn(&Node) -> Result<(), AppError> + Send + Sync,
{
    ctx.require_scope(Scope::Write)?;
    let edit = Edit::parse(&cmd)?;
    access::authorize_node(s, ctx, cmd.id, cmd.needed()).await?;
    let source = match edit.parent {
        Some(target) => Some(authorize_move(s, ctx, cmd.id, target).await?),
        None => None,
    };

    let mut tx = s.uow.begin().await?;
    let lock = lock_for(tx.as_mut(), ctx, &edit).await?;
    let node = lock_node(tx.as_mut(), ctx.tenant, cmd.id).await?;
    if source.is_some_and(|checked| node.parent != checked) {
        return Err(AppError::conflict(
            "the item moved while this request was checked; retry",
        ));
    }
    precondition(&node)?;
    let mut pending = Vec::new();
    if !edit.is_empty() {
        pending = apply(tx.as_mut(), s, ctx, node.clone(), edit, lock.as_ref()).await?;
    }
    if let Some(starred) = cmd.starred {
        star(tx.as_mut(), ctx, cmd.id, starred).await?;
    }
    let after = reload(tx.as_mut(), ctx.tenant, cmd.id).await?;
    let result = view(tx.as_mut(), ctx, after.clone()).await?;
    tx.commit().await?;
    let undo = MoveBack {
        before: node,
        after,
        actor: ctx.subject.clone(),
        at: s.clock.now(),
    };
    s.relationships.deliver(ctx.tenant, &pending, &undo).await?;
    Ok(result)
}

/// The deletion lock, taken before any node's, when the edit may move the node.
async fn lock_for(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    edit: &Edit,
) -> Result<Option<DeletionLock>, AppError> {
    match edit.parent {
        Some(_) => Ok(Some(lock_deletions(tx, ctx.tenant).await?)),
        None => Ok(None),
    }
}

/// A move needs `write` on the node (checked by the caller), on the folder it is in and on
/// the destination (access-control spec). An unreadable destination is 404; a current folder
/// without `write` is 403, since the caller reads the node in it. Returns the current folder,
/// which the transaction must still find.
async fn authorize_move(
    s: &Services,
    ctx: &RequestContext,
    id: NodeId,
    target: NodeId,
) -> Result<Option<NodeId>, AppError> {
    access::authorize_node(s, ctx, target, Access::Write).await?;
    let mut tx = s.uow.begin().await?;
    let from = reload(tx.as_mut(), ctx.tenant, id).await?.parent;
    tx.rollback().await?;
    if let Some(from) = from.filter(|f| *f != target) {
        access::authorize_known_node(s, ctx, from, Access::Write).await?;
    }
    Ok(from)
}

/// Writes the edit and appends its event, if anything changed. Returns the outbox entries of
/// a move, which needs the deletion `lock`.
async fn apply(
    tx: &mut dyn Tx,
    s: &Services,
    ctx: &RequestContext,
    before: Node,
    edit: Edit,
    lock: Option<&DeletionLock>,
) -> Result<Vec<OutboxId>, AppError> {
    if before.is_trashed() {
        return Err(DomainError::TrashState.into());
    }
    let mut node = before.clone();
    let target = edit.parent.filter(|p| Some(*p) != before.parent);
    let moving = target.zip(lock);
    if let Some(name) = edit.name {
        node.name = name;
    }
    if let Some(text) = edit.description {
        node.description = (!text.is_empty()).then_some(text);
    }
    if let Some(flag) = edit.confidential {
        set_confidential(&mut node, flag)?;
    }
    let renamed = node.name != before.name;
    if node == before && target.is_none() {
        return Ok(Vec::new());
    }
    check_locks(tx, ctx, &before, target, renamed, s.clock.now()).await?;
    if before.is_root() && (renamed || target.is_some()) {
        return Err(DomainError::DriveRoot.into());
    }
    node.touch(s.clock.now());
    let event = match moving {
        Some((target, lock)) => {
            let mover = Mover {
                by: Some(&ctx.subject),
                at: s.clock.now(),
            };
            move_node(tx, s, lock, &mut node, target, mover).await?
        }
        None => write_in_place(tx, &node, renamed).await?,
    };
    let event = describe_changes(event, &before, &node);
    let pending = event.outbox.clone();
    tx.events().append(&event.finish(ctx, &node)).await?;
    Ok(pending)
}

/// The WebDAV locks an edit must pass (decision C14): a rename or move detaches the node from
/// its folder and a move adds it to `target`; other edits write the node only.
async fn check_locks(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    before: &Node,
    target: Option<NodeId>,
    renamed: bool,
    at: Timestamp,
) -> Result<(), AppError> {
    if !renamed && target.is_none() {
        return locks::ensure_writable(tx, ctx, before.id, at).await;
    }
    locks::ensure_detachable(tx, ctx, before, at).await?;
    match target {
        Some(target) => locks::ensure_writable(tx, ctx, target, at).await,
        None => Ok(()),
    }
}

fn set_confidential(node: &mut Node, flag: bool) -> Result<(), AppError> {
    if flag && !node.is_folder() {
        return Err(AppError::invalid("only folders can be marked confidential"));
    }
    node.confidential = flag;
    Ok(())
}

/// Renames or describes the node where it is.
async fn write_in_place(tx: &mut dyn Tx, node: &Node, renamed: bool) -> Result<Change, AppError> {
    if renamed && let Some(parent) = node.parent {
        ensure_name_free(tx, node.tenant, parent, &node.name, Some(node.id)).await?;
    }
    tx.tree().update(node).await?;
    let kind = if renamed {
        EventKind::FileRenamed
    } else {
        EventKind::FileUpdated
    };
    Ok(Change::new(kind))
}

/// Moves the node (renamed already, if asked) under `target`, after the cycle, drive and
/// nesting checks, counting the height of the node's subtree. Legal holds on the folders it
/// leaves follow it (retention R7); the mover is not told.
async fn move_node(
    tx: &mut dyn Tx,
    s: &Services,
    lock: &DeletionLock,
    node: &mut Node,
    target: NodeId,
    mover: Mover<'_>,
) -> Result<Change, AppError> {
    let target = lock_node(tx, node.tenant, target).await?;
    let ancestors = tx.tree().ancestors(node.tenant, target.id).await?;
    let subtree_height = tx.tree().subtree_height(node.tenant, node.id).await?;
    let depth = Placement {
        node,
        target: &target,
        target_ancestors: &ancestors,
        subtree_height,
    }
    .check_move(s.settings.max_depth)?;
    ensure_name_free(tx, node.tenant, target.id, &node.name, Some(node.id)).await?;
    move_subtree(tx, lock, node, target.id, mover).await?;
    let old_parent = node.parent;
    node.parent = Some(target.id);
    node.depth = depth;
    tx.tree().update(node).await?;
    let mut change = Change::new(EventKind::FileMoved).change(
        "parent",
        old_parent.map(|p| p.to_string()),
        target.id.to_string(),
    );
    if let Some(from) = old_parent {
        change.outbox = enqueue(tx, reparent(node, from)?).await?;
    }
    Ok(change)
}

/// Adds the changed own-state fields to the event.
fn describe_changes(mut change: Change, before: &Node, after: &Node) -> Change {
    if before.name != after.name {
        change = change.change("name", before.name.as_str(), after.name.as_str());
    }
    if before.description != after.description {
        change = change.change(
            "description",
            before.description.clone(),
            after.description.clone(),
        );
    }
    if before.confidential != after.confidential {
        change = change.change("confidential", before.confidential, after.confidential);
        // Confidentiality changes how later uploads are encrypted: always audited.
        change.audited = true;
    }
    change
}

/// An event being assembled.
struct Change {
    kind: EventKind,
    fields: Vec<(&'static str, serde_json::Value, serde_json::Value)>,
    audited: bool,
    /// The `parent` rewrite of a move, to deliver after the commit.
    outbox: Vec<OutboxId>,
}

impl Change {
    fn new(kind: EventKind) -> Self {
        Self {
            kind,
            fields: Vec::new(),
            audited: false,
            outbox: Vec::new(),
        }
    }

    fn change(
        mut self,
        field: &'static str,
        old: impl Into<serde_json::Value>,
        new: impl Into<serde_json::Value>,
    ) -> Self {
        self.fields.push((field, old.into(), new.into()));
        self
    }

    fn finish(self, ctx: &RequestContext, node: &Node) -> NewEvent {
        let mut event = NewEvent::new(ctx.tenant, self.kind, Some(ctx.subject.clone())).node(node);
        for (field, old, new) in self.fields {
            event = event.change(field, old, new);
        }
        if self.audited { event.audited() } else { event }
    }
}

/// Stars or unstars for the caller; records the event only when it changed.
async fn star(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    id: NodeId,
    starred: bool,
) -> Result<(), AppError> {
    let changed = tx
        .stars()
        .set(ctx.tenant, &ctx.subject, id, starred)
        .await?;
    if !changed {
        return Ok(());
    }
    let node = reload(tx, ctx.tenant, id).await?;
    let kind = if starred {
        EventKind::FileStarred
    } else {
        EventKind::FileUnstarred
    };
    let event = NewEvent::new(ctx.tenant, kind, Some(ctx.subject.clone())).node(&node);
    tx.events().append(&event).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_domain::{DepthLimit, DriveRole};

    use rustdrive_domain::ShareRole;

    use super::super::testing::{file, folder, grant, stored};
    use crate::error::ErrorCode;
    use crate::fakes::{FakeWorld, TestAuthz};

    async fn patch(world: &FakeWorld, who: &str, cmd: UpdateNode) -> Result<NodeView, AppError> {
        update_node(&world.services, &world.ctx(who), cmd, |_| Ok(())).await
    }

    fn rename(id: NodeId, name: &str) -> UpdateNode {
        UpdateNode {
            name: Some(name.into()),
            ..UpdateNode::new(id)
        }
    }

    fn move_to(id: NodeId, parent: NodeId) -> UpdateNode {
        UpdateNode {
            parent: Some(parent),
            ..UpdateNode::new(id)
        }
    }

    #[tokio::test]
    async fn rename_bumps_the_revision_and_records_file_renamed() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "a").await;

        let view = patch(&world, "alice", rename(a.id, "b")).await.unwrap();

        assert_eq!(view.node.name.as_str(), "b");
        assert_eq!(view.node.revision, a.revision + 1);
        let events = world.uow.events_of(EventKind::FileRenamed).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].payload["name"]["old"], "a");
        assert_eq!(events[0].payload["name"]["new"], "b");
    }

    #[tokio::test]
    async fn renaming_onto_a_sibling_is_a_name_conflict() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "a").await;
        folder(&world, "alice", root.id, "b").await;

        let err = patch(&world, "alice", rename(a.id, "b")).await.unwrap_err();

        assert_eq!(err.code(), ErrorCode::NameConflict);
        assert_eq!(world.uow.events_of(EventKind::FileRenamed).await.len(), 0);
    }

    #[tokio::test]
    async fn an_unchanged_patch_records_nothing() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "a").await;

        let view = patch(&world, "alice", rename(a.id, "a")).await.unwrap();

        assert_eq!(view.node.revision, a.revision);
        let events = world.uow.state().await.events.events;
        assert_eq!(events.len(), 1, "only the creation");
    }

    #[tokio::test]
    async fn moving_a_folder_moves_its_subtree_with_one_event() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "A").await;
        let child = folder(&world, "alice", a.id, "child").await;
        let b = folder(&world, "alice", root.id, "B").await;

        let view = patch(&world, "alice", move_to(a.id, b.id)).await.unwrap();

        assert_eq!(view.node.parent, Some(b.id));
        assert_eq!(view.node.depth, 2);
        let child = stored(&world, child.id).await.unwrap();
        assert_eq!((child.parent, child.depth), (Some(a.id), 3));
        let events = world.uow.events_of(EventKind::FileMoved).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].payload["parent"]["new"], b.id.to_string());
        assert_eq!(world.uow.events_of(EventKind::FileRenamed).await.len(), 0);
    }

    #[tokio::test]
    async fn move_and_rename_in_one_patch() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "A").await;
        let b = folder(&world, "alice", root.id, "B").await;
        folder(&world, "alice", b.id, "A").await;

        let cmd = UpdateNode {
            name: Some("A2".into()),
            ..move_to(a.id, b.id)
        };
        let view = patch(&world, "alice", cmd).await.unwrap();

        assert_eq!(view.node.name.as_str(), "A2");
        let events = world.uow.events_of(EventKind::FileMoved).await;
        assert_eq!(events[0].payload["name"]["new"], "A2");
    }

    #[tokio::test]
    async fn moving_into_a_folder_with_the_same_name_is_a_conflict() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "A").await;
        let b = folder(&world, "alice", root.id, "B").await;
        folder(&world, "alice", b.id, "A").await;

        let err = patch(&world, "alice", move_to(a.id, b.id))
            .await
            .unwrap_err();

        assert_eq!(err.code(), ErrorCode::NameConflict);
        assert_eq!(stored(&world, a.id).await.unwrap().parent, Some(root.id));
    }

    #[tokio::test]
    async fn moving_into_itself_or_a_descendant_is_a_cycle() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "A").await;
        let child = folder(&world, "alice", a.id, "child").await;

        for target in [a.id, child.id] {
            let err = patch(&world, "alice", move_to(a.id, target))
                .await
                .unwrap_err();
            assert_eq!(err.code(), ErrorCode::Cycle);
        }
        assert_eq!(world.uow.events_of(EventKind::FileMoved).await.len(), 0);
    }

    #[tokio::test]
    async fn moving_a_tall_subtree_past_the_limit_is_refused() {
        let mut world = FakeWorld::new();
        world.services.settings.max_depth = DepthLimit::new(4);
        let (_, root) = world.personal_drive("alice").await;
        let tall = folder(&world, "alice", root.id, "tall").await;
        let t1 = folder(&world, "alice", tall.id, "t1").await;
        folder(&world, "alice", t1.id, "t2").await;
        let d1 = folder(&world, "alice", root.id, "d1").await;
        let d2 = folder(&world, "alice", d1.id, "d2").await;

        let err = patch(&world, "alice", move_to(tall.id, d2.id))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::DepthLimit);
        assert_eq!(stored(&world, tall.id).await.unwrap().parent, Some(root.id));

        patch(&world, "alice", move_to(tall.id, d1.id))
            .await
            .unwrap();
    }

    /// Access-control spec: a move needs `write` on the node, its current folder and the
    /// destination. An unreadable destination is 404; anything else missing is 403, and the
    /// node stays where it is.
    #[tokio::test]
    async fn a_move_needs_write_on_the_node_its_folder_and_the_destination() {
        let world = FakeWorld::with_authz(TestAuthz::Rebac);
        let (_, root) = world.personal_drive("alice").await;
        let from = folder(&world, "alice", root.id, "from").await;
        let to = folder(&world, "alice", root.id, "to").await;
        let read_only = folder(&world, "alice", root.id, "read-only").await;
        let hidden = folder(&world, "alice", root.id, "hidden").await;
        let (f, _) = file(&world, &from, "f.pdf", 1).await;
        grant(&world, &f, ShareRole::Editor, "bob").await;
        grant(&world, &to, ShareRole::Editor, "bob").await;
        grant(&world, &read_only, ShareRole::Viewer, "bob").await;

        let refused = |target: NodeId, code: ErrorCode| {
            let world = world.clone();
            async move {
                let err = patch(&world, "bob", move_to(f.id, target))
                    .await
                    .unwrap_err();
                assert_eq!(err.code(), code);
                assert_eq!(stored(&world, f.id).await.unwrap().parent, Some(from.id));
            }
        };
        refused(hidden.id, ErrorCode::NotFound).await;
        refused(read_only.id, ErrorCode::Forbidden).await;
        // Write on the file and the destination, but only an inherited nothing on its folder.
        refused(to.id, ErrorCode::Forbidden).await;
        let denials = world.uow.events_of(EventKind::AuthzDenied).await;
        assert_eq!(
            denials.last().unwrap().payload["target"],
            from.id.to_string()
        );
        assert_eq!(denials.last().unwrap().payload["needed"], "write");

        grant(&world, &from, ShareRole::Editor, "bob").await;
        let moved = patch(&world, "bob", move_to(f.id, to.id)).await.unwrap();
        assert_eq!(moved.node.parent, Some(to.id));
    }

    /// Phase-1 drive members write every folder of their drive, so their moves are unchanged.
    #[tokio::test]
    async fn a_drive_member_moves_between_folders_of_the_drive() {
        let world = FakeWorld::new();
        let (drive, root) = world.shared_drive("Team", "olga").await;
        world.add_member(drive.id, "bob", DriveRole::Member).await;
        let a = folder(&world, "olga", root.id, "a").await;
        let b = folder(&world, "olga", root.id, "b").await;
        let (f, _) = file(&world, &a, "f.pdf", 1).await;
        let moved = patch(&world, "bob", move_to(f.id, b.id)).await.unwrap();
        assert_eq!(moved.node.parent, Some(b.id));
    }

    #[tokio::test]
    async fn moves_stay_in_one_drive() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let (_, team_root) = world.shared_drive("Team", "alice").await;
        let a = folder(&world, "alice", root.id, "a").await;

        let err = patch(&world, "alice", move_to(a.id, team_root.id))
            .await
            .unwrap_err();

        assert_eq!(err.code(), ErrorCode::InvalidRequest);
    }

    #[tokio::test]
    async fn the_drive_root_cannot_be_renamed_or_moved() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "a").await;

        for cmd in [rename(root.id, "x"), move_to(root.id, a.id)] {
            let err = patch(&world, "alice", cmd).await.unwrap_err();
            assert_eq!(err.code(), ErrorCode::InvalidRequest);
        }
    }

    #[tokio::test]
    async fn a_trashed_node_cannot_be_edited() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "a").await;
        super::super::trash_node(&world.services, &world.ctx("alice"), a.id)
            .await
            .unwrap();

        let err = patch(&world, "alice", rename(a.id, "b")).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Conflict);
    }

    #[tokio::test]
    async fn description_and_confidential_record_file_updated_and_audit_the_flag() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "a").await;

        let cmd = UpdateNode {
            description: Some("notes".into()),
            confidential: Some(true),
            ..UpdateNode::new(a.id)
        };
        let view = patch(&world, "alice", cmd).await.unwrap();

        assert!(view.node.confidential);
        assert_eq!(view.node.description.as_deref(), Some("notes"));
        let events = world.uow.events_of(EventKind::FileUpdated).await;
        assert_eq!(events.len(), 1);
        assert!(events[0].audited);
        assert_eq!(events[0].payload["confidential"]["new"], true);

        let clear = UpdateNode {
            description: Some(String::new()),
            ..UpdateNode::new(a.id)
        };
        let view = patch(&world, "alice", clear).await.unwrap();
        assert_eq!(view.node.description, None);
    }

    #[tokio::test]
    async fn confidential_needs_a_folder_and_manage_access() {
        let world = FakeWorld::new();
        let (drive, root) = world.shared_drive("Team", "olga").await;
        world.add_member(drive.id, "bob", DriveRole::Member).await;
        let a = folder(&world, "olga", root.id, "a").await;
        let (f, _) = file(&world, &root, "f.pdf", 1).await;
        let flag = |id| UpdateNode {
            confidential: Some(true),
            ..UpdateNode::new(id)
        };

        let err = patch(&world, "bob", flag(a.id)).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);
        let err = patch(&world, "olga", flag(f.id)).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest);
    }

    #[tokio::test]
    async fn stars_are_per_user_and_need_only_read_access() {
        let world = FakeWorld::new();
        let (drive, root) = world.shared_drive("Team", "olga").await;
        world.add_member(drive.id, "bob", DriveRole::Member).await;
        world.authz.grant_drive("rita", drive.id, Access::Read);
        let a = folder(&world, "olga", root.id, "a").await;
        let star = |on| UpdateNode {
            starred: Some(on),
            ..UpdateNode::new(a.id)
        };

        assert!(patch(&world, "rita", star(true)).await.unwrap().starred);
        assert!(patch(&world, "rita", star(true)).await.unwrap().starred);
        let bobs = super::super::get_node(&world.services, &world.ctx("bob"), a.id)
            .await
            .unwrap();
        assert!(!bobs.starred, "user A's star is invisible to user B");
        assert_eq!(world.uow.events_of(EventKind::FileStarred).await.len(), 1);

        assert!(!patch(&world, "rita", star(false)).await.unwrap().starred);
        assert_eq!(world.uow.events_of(EventKind::FileUnstarred).await.len(), 1);
    }

    #[tokio::test]
    async fn a_failed_precondition_changes_nothing() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "a").await;

        let err = update_node(
            &world.services,
            &world.ctx("alice"),
            rename(a.id, "b"),
            |_| Err(AppError::new(ErrorCode::PreconditionFailed, "stale")),
        )
        .await
        .unwrap_err();

        assert_eq!(err.code(), ErrorCode::PreconditionFailed);
        assert_eq!(stored(&world, a.id).await.unwrap().name.as_str(), "a");
    }

    #[tokio::test]
    async fn a_rolled_back_move_leaves_no_event() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "A").await;
        let b = folder(&world, "alice", root.id, "B").await;
        world.uow.fail_next_commit();

        let err = patch(&world, "alice", move_to(a.id, b.id))
            .await
            .unwrap_err();

        assert_eq!(err.code(), ErrorCode::Unavailable);
        assert_eq!(world.uow.events_of(EventKind::FileMoved).await.len(), 0);
        assert_eq!(stored(&world, a.id).await.unwrap().parent, Some(root.id));
    }
}
