//! Delete a version that is not the current one.

use rustdrive_domain::{Access, EventKind, NewEvent, Scope};

use super::{VersionRef, ensure_live, load_file, load_version};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::usecases::{Services, access};

/// Deletes a non-current version, releases its blob (reference count -1) and records
/// `version.deleted` (audited). Keep-forever only shields a version from automatic pruning, so
/// it can still be deleted here.
///
/// Fails with `not_found` if the caller cannot read the file, `forbidden` without manage
/// access, and `conflict` for the current version or while the file is in the trash.
pub async fn delete_version(
    s: &Services,
    ctx: &RequestContext,
    target: VersionRef,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Write)?;
    access::authorize_node(s, ctx, target.file, Access::Manage).await?;

    let mut tx = s.uow.begin().await?;
    let node = load_file(tx.as_mut(), ctx.tenant, target.file, true).await?;
    ensure_live(&node)?;
    let version = load_version(tx.as_mut(), &node, target.version).await?;
    if node.current_version == Some(version.id) {
        return Err(AppError::conflict(
            "the current version cannot be deleted; restore another version first",
        ));
    }
    tx.versions().delete(ctx.tenant, version.id).await?;
    tx.blobs().add_refs(ctx.tenant, version.blob, -1).await?;
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::VersionDeleted,
        Some(ctx.subject.clone()),
    )
    .node(&node)
    .field("version", version.id.to_string())
    .field("number", version.number)
    .field("blob", version.blob.to_string());
    tx.events().append(&event).await?;
    tx.commit().await
}
