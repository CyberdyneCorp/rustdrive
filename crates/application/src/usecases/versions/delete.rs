//! Delete a version that is not the current one.

use rustdrive_domain::{Access, Deletion, EventKind, NewEvent, Scope};

use super::{VersionRef, ensure_live, load_file, load_version};
use crate::content::release_versions;
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::DeletionScope;
use crate::ports::tree_repo::DeletedVersion;
use crate::quota::Meter;
use crate::retention::{Refusal, RefusedOperation, lock_deletions, recorded};
use crate::usecases::{Services, access};

/// Deletes a non-current version, releases its blob (reference count -1) and its bytes from
/// its creator's usage, and records
/// `version.deleted` (audited). Keep-forever only shields a version from automatic pruning, so
/// it can still be deleted here.
///
/// Fails with `not_found` if the caller cannot read the file, `forbidden` without manage
/// access, `conflict` for the current version or while the file is in the trash, and `retained`
/// (with an audited `retention.refused`) when a legal hold or a minimum retention keeps it.
pub async fn delete_version(
    s: &Services,
    ctx: &RequestContext,
    target: VersionRef,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Write)?;
    access::authorize_node(s, ctx, target.file, Access::Manage).await?;
    let refusal = Refusal::new(
        ctx.tenant,
        Some(&ctx.subject),
        RefusedOperation::DeleteVersion,
    )
    .on(|e| {
        e.node_id(target.file)
            .field("version", target.version.to_string())
    });
    recorded(s.uow.as_ref(), refusal, delete(s, ctx, target).await).await
}

async fn delete(s: &Services, ctx: &RequestContext, target: VersionRef) -> Result<(), AppError> {
    let mut tx = s.uow.begin().await?;
    let lock = lock_deletions(tx.as_mut(), ctx.tenant).await?;
    let node = load_file(tx.as_mut(), ctx.tenant, target.file, true).await?;
    ensure_live(&node)?;
    let version = load_version(tx.as_mut(), &node, target.version).await?;
    if node.current_version == Some(version.id) {
        return Err(AppError::conflict(
            "the current version cannot be deleted; restore another version first",
        ));
    }
    let versions = [version.id];
    let scope = DeletionScope::Versions(&versions);
    lock.ensure_deletable(tx.as_mut(), scope, Deletion::Requested)
        .await?;
    tx.versions().delete(ctx.tenant, version.id).await?;
    let deleted = DeletedVersion {
        blob: version.blob,
        size: version.size,
        created_by: version.created_by.clone(),
    };
    let meter = Meter::new(&s.settings.quotas.levels, Some(&ctx.subject), s.clock.now());
    release_versions(tx.as_mut(), meter, ctx.tenant, &[deleted]).await?;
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
