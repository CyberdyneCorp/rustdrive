//! Restore an old version by copying it into a new current version.

use rustdrive_domain::{Access, BlobState, EventKind, NewEvent, Scope, Version, VersionId};

use super::{VersionRef, VersionView, ensure_live, load_file, load_version};
use crate::content::{Charge, reference_version};
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::quota::Meter;
use crate::usecases::{Services, access, locks};

/// Makes a new current version that references the restored version's blob (reference count
/// +1), so history stays intact, and records `version.created`. The new version adds the
/// restored version's bytes to the restorer's usage (quotas, owner answer 5). The new version has no label
/// and is not kept forever. Restoring the current version is allowed and makes a copy too.
///
/// Fails with `not_found` if the caller cannot read the file, `forbidden` without write access,
/// `conflict` while the file is in the trash, `content_destroyed` if the version's content
/// was crypto-shredded, and `quota_exceeded` past the tenant's limit or the caller's cap.
pub async fn restore_version(
    s: &Services,
    ctx: &RequestContext,
    target: VersionRef,
) -> Result<VersionView, AppError> {
    ctx.require_scope(Scope::Write)?;
    access::authorize_node(s, ctx, target.file, Access::Write).await?;

    let mut tx = s.uow.begin().await?;
    let mut node = load_file(tx.as_mut(), ctx.tenant, target.file, true).await?;
    ensure_live(&node)?;
    locks::ensure_writable(tx.as_mut(), ctx, node.id, s.clock.now()).await?;
    let old = load_version(tx.as_mut(), &node, target.version).await?;
    let blob = tx
        .blobs()
        .get(ctx.tenant, old.blob)
        .await?
        .ok_or_else(|| AppError::internal("a version references a missing blob"))?;
    if blob.state == BlobState::Destroyed {
        return Err(AppError::new(
            ErrorCode::ContentDestroyed,
            "this version's content was destroyed",
        ));
    }

    let now = s.clock.now();
    let new = Version {
        id: VersionId::from_uuid(s.ids.next()),
        number: tx.versions().next_number(ctx.tenant, node.id).await?,
        label: None,
        keep_forever: false,
        created_by: ctx.subject.clone(),
        created_at: now,
        ..old.clone()
    };
    tx.versions().insert(&new).await?;
    let meter = Meter::new(&s.settings.quotas.levels, Some(&ctx.subject), now);
    reference_version(tx.as_mut(), meter, &new, Charge::Checked).await?;
    node.current_version = Some(new.id);
    node.size = new.size;
    node.mime_type = Some(new.mime_type.clone());
    node.touch(now);
    tx.tree().update(&node).await?;
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::VersionCreated,
        Some(ctx.subject.clone()),
    )
    .node(&node)
    .field("version", new.id.to_string())
    .field("number", new.number)
    .field("size", new.size)
    .field("restored_from", old.id.to_string());
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(VersionView::of(&node, new))
}
