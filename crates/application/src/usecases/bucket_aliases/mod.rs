//! Admin-managed S3 bucket aliases (task 2.2, design D-4a.2, decisions C6 and C16 of D-4a.6).
//!
//! An alias is an S3-only bucket name for a folder. Every operation needs `rustdrive:admin`
//! and the tenant admin role (403 and `authz.denied` otherwise). Creating one needs a folder
//! the admin can read (404 otherwise, as for any unreadable node) that is live (400 otherwise)
//! and a valid bucket name that is no drive slug, not `personal` and no other alias (409
//! `name_conflict`). Creation and deletion write the hidden, audited `bucket_alias.created` and
//! `bucket_alias.deleted` events. Resolving aliases is [`super::object_paths`]'s.

#[cfg(test)]
mod tests;

use rustdrive_domain::{
    Access, BucketAlias, DriveSlug, EventKind, NewEvent, NodeId, NodeKind, Role, Scope,
};

use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::ports::page::{Page, PageRequest};
use crate::usecases::{Services, access};

/// The tenant's aliases, by name.
pub async fn list_bucket_aliases(
    s: &Services,
    ctx: &RequestContext,
    page: &PageRequest,
) -> Result<Page<BucketAlias>, AppError> {
    authorize(s, ctx, "bucket_aliases.list").await?;
    let mut tx = s.uow.begin().await?;
    tx.bucket_aliases().list(ctx.tenant, page).await
}

/// Maps bucket `name` to `folder`.
pub async fn create_bucket_alias(
    s: &Services,
    ctx: &RequestContext,
    name: &str,
    folder: NodeId,
) -> Result<BucketAlias, AppError> {
    authorize(s, ctx, "bucket_aliases.create").await?;
    let name = DriveSlug::parse(name)?;
    if name.is_personal_alias() {
        return Err(taken());
    }
    access::authorize_node(s, ctx, folder, Access::Read).await?;
    let mut tx = s.uow.begin().await?;
    let node = tx
        .tree()
        .get(ctx.tenant, folder)
        .await?
        .ok_or_else(AppError::not_found)?;
    if node.kind != NodeKind::Folder || node.is_trashed() {
        return Err(AppError::invalid(
            "an alias maps to a folder that is not in the trash",
        ));
    }
    if tx.drives().by_slug(ctx.tenant, &name).await?.is_some() {
        return Err(taken());
    }
    let alias = BucketAlias {
        tenant: ctx.tenant,
        name,
        node: folder,
        created_by: ctx.subject.clone(),
        created_at: s.clock.now(),
    };
    if !tx.bucket_aliases().insert(&alias).await? {
        return Err(taken());
    }
    let event = alias_event(&alias, EventKind::BucketAliasCreated, ctx);
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(alias)
}

/// Removes the alias `name`; the folder is unchanged. 404 when there is none.
pub async fn delete_bucket_alias(
    s: &Services,
    ctx: &RequestContext,
    name: &str,
) -> Result<(), AppError> {
    authorize(s, ctx, "bucket_aliases.delete").await?;
    let name = DriveSlug::parse(name).map_err(|_| AppError::not_found())?;
    let mut tx = s.uow.begin().await?;
    let alias = tx
        .bucket_aliases()
        .get(ctx.tenant, &name)
        .await?
        .ok_or_else(AppError::not_found)?;
    if !tx.bucket_aliases().delete(ctx.tenant, &name).await? {
        return Err(AppError::not_found());
    }
    let event = alias_event(&alias, EventKind::BucketAliasDeleted, ctx);
    tx.events().append(&event).await?;
    tx.commit().await
}

/// `rustdrive:admin` and the admin role.
async fn authorize(
    s: &Services,
    ctx: &RequestContext,
    operation: &'static str,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Admin)?;
    access::require_role_for(s, ctx, &[Role::Admin], operation).await
}

fn taken() -> AppError {
    AppError::new(
        ErrorCode::NameConflict,
        "this bucket name is taken by a drive or another alias",
    )
}

fn alias_event(alias: &BucketAlias, kind: EventKind, ctx: &RequestContext) -> NewEvent {
    NewEvent::new(alias.tenant, kind, Some(ctx.subject.clone()))
        .node_id(alias.node)
        .field("name", alias.name.as_str())
}
