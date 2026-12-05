//! The tenant's catalog: `/v1/labels`. Every member lists it; admins and members create
//! labels (guests 403); only admins rename, recolor and delete them, with the `rustdrive:admin`
//! scope. A name taken by another label, ignoring case, is 409 `name_conflict`.

use rustdrive_domain::{EventKind, Label, LabelColor, LabelId, LabelName, NewEvent, Role, Scope};

use super::{Change, labels_changed};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::usecases::{Services, access};

/// Who creates labels.
const CREATORS: [Role; 2] = [Role::Admin, Role::Member];
/// Who renames, recolors and deletes them.
const EDITORS: [Role; 1] = [Role::Admin];

/// Node lookups per query while a deletion writes its events.
const NODE_BATCH: usize = 1000;

/// A label to add to the catalog, as the caller sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewLabel {
    pub name: String,
    pub color: String,
}

/// A rename, a recolor or both; `None` keeps the property.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LabelChanges {
    pub name: Option<String>,
    pub color: Option<String>,
}

/// The catalog, by name ignoring case.
pub async fn list_labels(
    s: &Services,
    ctx: &RequestContext,
    page: &PageRequest,
) -> Result<Page<Label>, AppError> {
    ctx.require_scope(Scope::Read)?;
    let mut tx = s.uow.begin().await?;
    tx.labels().list(ctx.tenant, page).await
}

/// Adds a label to the catalog.
pub async fn create_label(
    s: &Services,
    ctx: &RequestContext,
    cmd: NewLabel,
) -> Result<Label, AppError> {
    ctx.require_scope(Scope::Write)?;
    access::require_role_for(s, ctx, &CREATORS, "labels.create").await?;
    let label = Label {
        id: LabelId::from_uuid(s.ids.next()),
        tenant: ctx.tenant,
        name: LabelName::parse(cmd.name)?,
        color: LabelColor::parse(&cmd.color)?,
        created_by: ctx.subject.clone(),
        created_at: s.clock.now(),
    };
    let mut tx = s.uow.begin().await?;
    tx.labels().create(&label).await?;
    let event = catalog_event(ctx, EventKind::LabelCreated, &label)
        .field("name", label.name.as_str())
        .field("color", label.color.as_str());
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(label)
}

/// Renames or recolors label `id`; a change to nothing records nothing.
pub async fn update_label(
    s: &Services,
    ctx: &RequestContext,
    id: LabelId,
    changes: LabelChanges,
) -> Result<Label, AppError> {
    authorize_edit(s, ctx, "labels.update").await?;
    let name = changes.name.map(LabelName::parse).transpose()?;
    let color = changes
        .color
        .as_deref()
        .map(LabelColor::parse)
        .transpose()?;
    let mut tx = s.uow.begin().await?;
    let before = tx
        .labels()
        .get(ctx.tenant, id)
        .await?
        .ok_or_else(AppError::not_found)?;
    let after = Label {
        name: name.unwrap_or_else(|| before.name.clone()),
        color: color.unwrap_or_else(|| before.color.clone()),
        ..before.clone()
    };
    if after == before {
        return Ok(after);
    }
    if !tx.labels().update(&after).await? {
        return Err(AppError::not_found());
    }
    tx.events()
        .append(&updated_event(ctx, &before, &after))
        .await?;
    tx.commit().await?;
    Ok(after)
}

/// Deletes label `id` and detaches it from every node, writing one `metadata.updated` per
/// node, all in one transaction (decision C6).
pub async fn delete_label(s: &Services, ctx: &RequestContext, id: LabelId) -> Result<(), AppError> {
    authorize_edit(s, ctx, "labels.delete").await?;
    let mut tx = s.uow.begin().await?;
    let label = tx
        .labels()
        .get(ctx.tenant, id)
        .await?
        .ok_or_else(AppError::not_found)?;
    let nodes = tx
        .labels()
        .delete(ctx.tenant, id)
        .await?
        .ok_or_else(AppError::not_found)?;
    let event = catalog_event(ctx, EventKind::LabelDeleted, &label)
        .field("name", label.name.as_str())
        .field("nodes", nodes.len());
    tx.events().append(&event).await?;
    for chunk in nodes.chunks(NODE_BATCH) {
        for node in tx.tree().get_many(ctx.tenant, chunk).await? {
            let event =
                labels_changed(ctx, &node, id, Change::Detached).field("reason", "label_deleted");
            tx.events().append(&event).await?;
        }
    }
    tx.commit().await
}

/// Renaming, recoloring and deleting change the whole tenant: the `rustdrive:admin` scope and
/// the admin role.
async fn authorize_edit(
    s: &Services,
    ctx: &RequestContext,
    operation: &'static str,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Admin)?;
    access::require_role_for(s, ctx, &EDITORS, operation).await
}

fn catalog_event(ctx: &RequestContext, kind: EventKind, label: &Label) -> NewEvent {
    NewEvent::new(ctx.tenant, kind, Some(ctx.subject.clone())).field("label", label.id.to_string())
}

/// `label.updated` with each changed property as `{old, new}`.
fn updated_event(ctx: &RequestContext, before: &Label, after: &Label) -> NewEvent {
    let mut event = catalog_event(ctx, EventKind::LabelUpdated, after);
    if before.name != after.name {
        event = event.change("name", before.name.as_str(), after.name.as_str());
    }
    if before.color != after.color {
        event = event.change("color", before.color.as_str(), after.color.as_str());
    }
    event
}
