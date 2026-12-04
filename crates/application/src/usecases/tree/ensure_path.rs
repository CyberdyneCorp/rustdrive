//! `ensure_path`: the shared path-creation step of path-based interfaces (S3, WebDAV, sync from
//! phase 4a on; decision A6). It walks a folder path below a start folder, creating the missing
//! folders, under the same nesting limit as every other tree operation.

use rustdrive_domain::{
    Access, DepthLimit, DomainError, NewNode, Node, NodeId, NodeKind, NodeName, Scope,
};

use super::create::created_event;
use super::lock_node;
use crate::context::RequestContext;
use crate::error::AppError;
use crate::outbox::tuples::enqueue_parents;
use crate::outbox::undo::RemoveCreated;
use crate::usecases::{Services, access};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnsurePath {
    /// The folder the path starts in (a drive root for an S3 key).
    pub start: NodeId,
    /// Folder names, outermost first.
    pub folders: Vec<String>,
    /// The caller will put a file in the last folder, so it counts one level more.
    pub for_file: bool,
}

impl EnsurePath {
    /// The folders of a `/`-separated path such as an S3 key's prefix; empty segments are
    /// skipped.
    pub fn from_path(start: NodeId, path: &str, for_file: bool) -> Self {
        Self {
            start,
            folders: path
                .split('/')
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
            for_file,
        }
    }
}

/// Returns the last folder of the path (the start folder for an empty path), creating every
/// missing folder in one transaction with one `file.created` each.
///
/// Fails, creating nothing, with `depth_limit` when the path (plus the file, with `for_file`)
/// would go deeper than the nesting limit, `invalid_request` for an invalid name or a path
/// through a file, `conflict` through a trashed folder.
pub async fn ensure_path(
    s: &Services,
    ctx: &RequestContext,
    cmd: EnsurePath,
) -> Result<Node, AppError> {
    ctx.require_scope(Scope::Write)?;
    let names = cmd
        .folders
        .into_iter()
        .map(NodeName::parse)
        .collect::<Result<Vec<_>, _>>()?;
    access::authorize_node(s, ctx, cmd.start, Access::Write).await?;

    let mut tx = s.uow.begin().await?;
    let mut current = lock_node(tx.as_mut(), ctx.tenant, cmd.start).await?;
    current.ensure_live_folder()?;
    let levels = names.len() + usize::from(cmd.for_file);
    check_depth(s.settings.max_depth, current.depth, levels)?;
    let mut created = Vec::new();
    for name in names {
        let existing = tx.tree().find_child(ctx.tenant, current.id, &name).await?;
        current = if let Some(folder) = existing {
            folder.ensure_live_folder()?;
            folder
        } else {
            let new = NewNode {
                id: NodeId::from_uuid(s.ids.next()),
                kind: NodeKind::Folder,
                name,
                created_by: ctx.subject.clone(),
                at: s.clock.now(),
            };
            let folder = Node::child_of(&current, new, s.settings.max_depth)?;
            tx.tree().insert(&folder).await?;
            let event = created_event(ctx, &folder, &current);
            tx.events().append(&event).await?;
            created.push(folder.clone());
            folder
        };
    }
    let pending = enqueue_parents(tx.as_mut(), &created).await?;
    tx.commit().await?;
    if let Some(first) = created.first() {
        let undo = RemoveCreated {
            tenant: ctx.tenant,
            node: first.id,
            actor: ctx.subject.clone(),
            upload: None,
        };
        s.relationships.deliver(ctx.tenant, &pending, &undo).await?;
    }
    Ok(current)
}

/// Fails unless `levels` more levels below a folder at `depth` fit under `limit`.
fn check_depth(limit: DepthLimit, depth: u16, levels: usize) -> Result<(), DomainError> {
    let Some(height) = levels.checked_sub(1) else {
        return Ok(());
    };
    let height = u16::try_from(height).unwrap_or(u16::MAX);
    limit.place(depth, height).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_domain::EventKind;

    use super::super::testing::{file, folder};
    use crate::error::ErrorCode;
    use crate::fakes::FakeWorld;

    async fn ensure(world: &FakeWorld, cmd: EnsurePath) -> Result<Node, AppError> {
        ensure_path(&world.services, &world.ctx("alice"), cmd).await
    }

    #[tokio::test]
    async fn creates_missing_folders_and_reuses_existing_ones() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "a").await;

        let c = ensure(&world, EnsurePath::from_path(root.id, "a//b/c/", true))
            .await
            .unwrap();

        assert_eq!((c.name.as_str(), c.depth), ("c", 3));
        let state = world.uow.state().await;
        let b = &state.tree.nodes[&c.parent.unwrap()];
        assert_eq!(b.parent, Some(a.id), "`a` is reused");
        assert_eq!(world.uow.events_of(EventKind::FileCreated).await.len(), 3);

        let again = ensure(&world, EnsurePath::from_path(root.id, "a/b/c", false))
            .await
            .unwrap();
        assert_eq!(again.id, c.id);
        assert_eq!(world.uow.events_of(EventKind::FileCreated).await.len(), 3);
    }

    #[tokio::test]
    async fn a_path_past_the_limit_creates_nothing() {
        let mut world = FakeWorld::new();
        world.services.settings.max_depth = DepthLimit::new(3);
        let (_, root) = world.personal_drive("alice").await;
        let events_before = world.uow.state().await.events.events.len();

        let err = ensure(&world, EnsurePath::from_path(root.id, "a/b/c", true))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::DepthLimit);
        let state = world.uow.state().await;
        assert_eq!(state.tree.nodes.len(), 1, "only the root");
        assert_eq!(state.events.events.len(), events_before);

        ensure(&world, EnsurePath::from_path(root.id, "a/b/c", false))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn the_limit_counts_from_the_start_folder() {
        let mut world = FakeWorld::new();
        world.services.settings.max_depth = DepthLimit::new(2);
        let (_, root) = world.personal_drive("alice").await;
        let a = folder(&world, "alice", root.id, "a").await;

        let err = ensure(&world, EnsurePath::from_path(a.id, "b", true))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::DepthLimit);
        let empty = ensure(&world, EnsurePath::from_path(a.id, "", true))
            .await
            .unwrap();
        assert_eq!(empty.id, a.id);
    }

    #[tokio::test]
    async fn a_path_through_a_file_or_with_a_bad_name_is_invalid() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        file(&world, &root, "f", 1).await;

        for path in ["f/x", "ok/..", "a/ b"] {
            let err = ensure(&world, EnsurePath::from_path(root.id, path, false))
                .await
                .unwrap_err();
            assert_eq!(err.code(), ErrorCode::InvalidRequest, "{path}");
        }
        assert_eq!(world.uow.state().await.tree.nodes.len(), 2);
    }

    #[tokio::test]
    async fn the_caller_needs_write_access_to_the_start() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let err = ensure_path(
            &world.services,
            &world.ctx("bob"),
            EnsurePath::from_path(root.id, "a", false),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
    }
}
