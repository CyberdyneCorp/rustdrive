//! A new file, or a new version of a file, holding another file's current content: S3
//! `CopyObject` (task 2.4). The new version references the source's blob (one more
//! reference), so no byte is read or written in blob storage, and the commit is an upload's:
//! `file.created` or `version.created`, the pre-commit hook and the WebDAV lock check.

use rustdrive_domain::{Access, Blob, BlobState, NodeId, NodeKind, Scope, UploadTarget};

use super::commit::{NewContent, record_version};
use super::simple::Uploaded;
use super::target::{self, Placement};
use crate::content::Charge;
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::outbox::undo::RemoveCreated;
use crate::uow::Tx;
use crate::usecases::hooks::content::HookContent;
use crate::usecases::hooks::pre_commit::{PreCommitInput, pre_commit};
use crate::usecases::{Services, access};

/// The file whose current content is reused, and where it goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReuseContent {
    pub source: NodeId,
    pub target: UploadTarget,
    /// The new version's MIME type; the source version's when `None`.
    pub mime_type: Option<String>,
}

/// Adds a version sharing `source`'s current blob to the target, in one transaction after
/// the pre-commit hooks accepted it (they run between a read and the commit transaction).
///
/// Needs read access to the source and write access to the target. Fails with `not_found`
/// when the caller cannot read the source or it has no content, `invalid_request` for a
/// source that is not a file, `content_destroyed` for shredded content, and like an upload
/// when the target cannot take the file. A source whose content changes while the hooks run
/// is 409 `conflict`.
pub async fn reuse_content(
    s: &Services,
    ctx: &RequestContext,
    cmd: ReuseContent,
) -> Result<Uploaded, AppError> {
    ctx.require_scope(Scope::Write)?;
    access::authorize_node(s, ctx, cmd.source, Access::Read).await?;
    target::authorize(s, ctx, &cmd.target).await?;

    let mut tx = s.uow.begin().await?;
    let (blob, source_mime) = source_content(tx.as_mut(), ctx, cmd.source).await?;
    drop(tx);
    let mime_type = cmd.mime_type.unwrap_or(source_mime);
    let input = PreCommitInput {
        target: &cmd.target,
        mime_type: &mime_type,
        content: HookContent::Blob(blob.clone()),
    };
    let accepted = pre_commit(s, ctx, input).await?;

    let mut tx = s.uow.begin().await?;
    let (current, _) = source_content(tx.as_mut(), ctx, cmd.source).await?;
    if current.id != blob.id {
        return Err(AppError::conflict(
            "the source's content changed during the copy; retry",
        ));
    }
    let placement =
        target::locate(tx.tree(), ctx.tenant, &cmd.target, s.settings.max_depth).await?;
    let starred = match &placement {
        Placement::NewFile { .. } => false,
        Placement::NewVersion { file } => {
            let ids = [file.id];
            let starred = tx.stars().starred_among(ctx.tenant, &ctx.subject, &ids);
            !starred.await?.is_empty()
        }
    };
    let content = NewContent {
        placement,
        blob: &current,
        mime_type: &mime_type,
        accepted: &accepted,
        charge: Charge::Checked,
    };
    let (node, version, pending) = record_version(s, ctx, tx.as_mut(), content).await?;
    tx.commit().await?;
    let undo = RemoveCreated::new(ctx, vec![node.clone()], None);
    s.relationships.deliver(ctx.tenant, &pending, &undo).await?;
    Ok(Uploaded {
        node,
        version,
        starred,
    })
}

/// The source file's current blob and MIME type: not found unless it is a live file with
/// content, `content_destroyed` once its content is shredded.
async fn source_content(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    source: NodeId,
) -> Result<(Blob, String), AppError> {
    let source = tx
        .tree()
        .get(ctx.tenant, source)
        .await?
        .filter(|n| !n.is_trashed())
        .ok_or_else(AppError::not_found)?;
    if source.kind != NodeKind::File {
        return Err(AppError::invalid("only a file's content can be copied"));
    }
    let current = source.current_version.ok_or_else(AppError::not_found)?;
    let version = tx
        .version_history()
        .get(ctx.tenant, current)
        .await?
        .ok_or_else(AppError::not_found)?;
    let blob = tx
        .blobs()
        .get(ctx.tenant, version.blob)
        .await?
        .ok_or_else(|| AppError::internal("the blob of a version is missing"))?;
    if blob.state == BlobState::Destroyed {
        return Err(AppError::new(
            ErrorCode::ContentDestroyed,
            "the source's content was destroyed",
        ));
    }
    Ok((blob, version.mime_type))
}
