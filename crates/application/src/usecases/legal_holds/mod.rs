//! Legal holds: content a tenant must keep (retention R7 to R9).
//!
//! | Use case | Does | Event |
//! | --- | --- | --- |
//! | [`place_hold`] | a named hold with a reason, on files, folders, drives and users | `legal_hold.placed` |
//! | [`add_targets`] | puts an active hold on more of them | `legal_hold.changed` |
//! | [`lift_hold`] | ends a hold, with a reason and its name typed | `legal_hold.released` |
//! | [`list_holds`], [`get_hold`], [`list_targets`] | what is held | none |
//!
//! Each needs the `rustdrive:admin` scope and `drive.admin.legal_hold`, which the admin role does
//! not imply; a missing permission is 403 and an audited `authz.denied` naming the operation.
//! The permission gives no access to content: targets are answered as IDs and kinds, never with
//! a name or anything else read from the node. The events are audited and hidden from the feed
//! and webhooks.
//!
//! A hold is in force when its request succeeds. Placing one, and adding to one, waits for the
//! deletions in flight, because both take the tenant's deletion lock exclusively
//! ([`crate::retention::gate`]); a delete in parts stops at its next part. What such a delete
//! already took is gone, so the answer names the targets it took something from
//! ([`HoldChange::partly_deleted`]).

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;

use rustdrive_domain::{
    DriveId, EventKind, HeldTarget, HoldId, HoldTarget, LegalHold, MAX_HOLD_TARGETS, NewEvent,
    NodeId, Permission, Scope, SubjectId,
};
use serde_json::{Value, json};

use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::ports::HoldSummary;
use crate::ports::page::{Page, PageRequest};
use crate::uow::Tx;
use crate::usecases::{Services, access};

/// What a caller puts a hold on.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HoldOn {
    /// A file, or a folder with everything below it, live or in the trash.
    Node(NodeId),
    /// A drive with everything in it.
    Drive(DriveId),
    /// The user's personal drive and every version they created, in any drive.
    User(SubjectId),
}

/// A hold to place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceHold {
    pub name: String,
    pub reason: String,
    /// 1 to [`MAX_HOLD_TARGETS`] different targets.
    pub targets: Vec<HoldOn>,
}

/// A hold to lift.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiftHold {
    pub id: HoldId,
    pub reason: String,
    /// The hold's name, typed by the person who lifts it.
    pub confirm_name: String,
}

/// A hold as a request left it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldChange {
    pub hold: HoldSummary,
    /// The targets the hold was not on before.
    pub added: Vec<HoldTarget>,
    /// Those of `added` that a permanent delete had already started on: part of their content is
    /// gone, and the hold keeps the rest.
    pub partly_deleted: Vec<HoldTarget>,
}

/// Places a hold on `cmd.targets`; they are covered when this returns.
///
/// Fails with `invalid_request` for an empty or too long name or reason, no target, more than
/// [`MAX_HOLD_TARGETS`], or a shortcut; `not_found` for a node or drive the tenant does not
/// have; `invalid_subject` for a user who never signed in to it. Nothing is placed then.
pub async fn place_hold(
    s: &Services,
    ctx: &RequestContext,
    cmd: PlaceHold,
) -> Result<HoldChange, AppError> {
    authorize(s, ctx, "legal_hold.place").await?;
    let hold = LegalHold {
        id: HoldId::from_uuid(s.ids.next()),
        tenant: ctx.tenant,
        name: LegalHold::parse_name(&cmd.name)?,
        reason: LegalHold::parse_reason(&cmd.reason)?,
        placed_by: ctx.subject.clone(),
        placed_at: s.clock.now(),
        release: None,
    };
    let asked = distinct(cmd.targets)?;
    let mut tx = s.uow.begin().await?;
    // Before the targets are read: nothing is deleted from here on.
    tx.legal_holds().insert(&hold).await?;
    let change = extend(tx.as_mut(), s, ctx, hold.id, asked).await?;
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::LegalHoldPlaced,
        Some(ctx.subject.clone()),
    )
    .field("hold", hold.id.to_string())
    .field("name", hold.name.as_str())
    .field("reason", hold.reason.as_str())
    .field("targets", described(&change.added));
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(change)
}

/// Puts the active hold `id` on `targets` too. Those it is on already change nothing.
///
/// Fails as [`place_hold`] does for the targets, counting those a person put on the hold before;
/// `not_found` for an unknown hold, `conflict` for a lifted one.
pub async fn add_targets(
    s: &Services,
    ctx: &RequestContext,
    id: HoldId,
    targets: Vec<HoldOn>,
) -> Result<HoldChange, AppError> {
    authorize(s, ctx, "legal_hold.add_targets").await?;
    let asked = distinct(targets)?;
    let mut tx = s.uow.begin().await?;
    tx.retention().lock_exclusive(ctx.tenant).await?;
    let change = extend(tx.as_mut(), s, ctx, id, asked).await?;
    if !change.added.is_empty() {
        let event = NewEvent::new(
            ctx.tenant,
            EventKind::LegalHoldChanged,
            Some(ctx.subject.clone()),
        )
        .field("hold", id.to_string())
        .field("added", described(&change.added));
        tx.events().append(&event).await?;
    }
    tx.commit().await?;
    Ok(change)
}

/// Lifts a hold for good. Content another hold covers stays kept, and automatic deletion waits 7
/// more days (R8).
///
/// Fails with `invalid_request` without a reason or when `confirm_name` is not the hold's name,
/// `not_found` for an unknown hold, `conflict` for one lifted already.
pub async fn lift_hold(
    s: &Services,
    ctx: &RequestContext,
    cmd: LiftHold,
) -> Result<HoldSummary, AppError> {
    authorize(s, ctx, "legal_hold.lift").await?;
    let reason = LegalHold::parse_reason(&cmd.reason)?;
    let mut tx = s.uow.begin().await?;
    let found = summary(tx.as_mut(), ctx, cmd.id).await?;
    if cmd.confirm_name.trim() != found.hold.name {
        return Err(AppError::invalid(
            "the confirmation does not repeat the legal hold's name",
        ));
    }
    let lifted = tx
        .legal_holds()
        .release(ctx.tenant, cmd.id, &ctx.subject, &reason)
        .await?
        .ok_or_else(|| AppError::conflict("the legal hold is lifted already"))?;
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::LegalHoldReleased,
        Some(ctx.subject.clone()),
    )
    .field("hold", cmd.id.to_string())
    .field("name", lifted.name.as_str())
    .field("reason", reason);
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(HoldSummary {
        hold: lifted,
        ..found
    })
}

/// The tenant's holds, newest first; only the active ones with `active_only`.
pub async fn list_holds(
    s: &Services,
    ctx: &RequestContext,
    active_only: bool,
    page: &PageRequest,
) -> Result<Page<HoldSummary>, AppError> {
    authorize(s, ctx, "legal_hold.list").await?;
    let mut tx = s.uow.begin().await?;
    tx.legal_holds().list(ctx.tenant, active_only, page).await
}

/// One hold; `not_found` when the tenant has none of this ID.
pub async fn get_hold(
    s: &Services,
    ctx: &RequestContext,
    id: HoldId,
) -> Result<HoldSummary, AppError> {
    authorize(s, ctx, "legal_hold.get").await?;
    let mut tx = s.uow.begin().await?;
    summary(tx.as_mut(), ctx, id).await
}

/// What a hold is on, oldest first, with the nodes that moves out of a held folder added.
pub async fn list_targets(
    s: &Services,
    ctx: &RequestContext,
    id: HoldId,
    page: &PageRequest,
) -> Result<Page<HeldTarget>, AppError> {
    authorize(s, ctx, "legal_hold.list_targets").await?;
    let mut tx = s.uow.begin().await?;
    summary(tx.as_mut(), ctx, id).await?;
    tx.legal_holds().targets(ctx.tenant, id, page).await
}

/// The admin scope and `drive.admin.legal_hold`; a missing permission is recorded as a denial.
async fn authorize(
    s: &Services,
    ctx: &RequestContext,
    operation: &'static str,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Admin)?;
    access::require_permission_for(s, ctx, Permission::AdminLegalHold, Some(operation)).await
}

async fn summary(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    id: HoldId,
) -> Result<HoldSummary, AppError> {
    let found = tx.legal_holds().get(ctx.tenant, id).await?;
    found.ok_or_else(AppError::not_found)
}

/// The different targets asked for: at least one, at most [`MAX_HOLD_TARGETS`].
fn distinct(targets: Vec<HoldOn>) -> Result<BTreeSet<HoldOn>, AppError> {
    let targets: BTreeSet<HoldOn> = targets.into_iter().collect();
    if targets.is_empty() {
        return Err(AppError::invalid("a legal hold needs at least one target"));
    }
    if targets.len() > MAX_HOLD_TARGETS {
        return Err(too_many());
    }
    Ok(targets)
}

fn too_many() -> AppError {
    AppError::invalid(format!(
        "a legal hold is on at most {MAX_HOLD_TARGETS} files, folders, drives and users"
    ))
}

/// Puts hold `id` on `asked`, in a transaction that holds the deletion lock exclusively.
async fn extend(
    tx: &mut dyn Tx,
    s: &Services,
    ctx: &RequestContext,
    id: HoldId,
    asked: BTreeSet<HoldOn>,
) -> Result<HoldChange, AppError> {
    let mut targets = Vec::with_capacity(asked.len());
    for on in asked {
        targets.push(resolve(tx, ctx, on).await?);
    }
    let (by, at) = (&ctx.subject, s.clock.now());
    let added = tx
        .legal_holds()
        .add_targets(ctx.tenant, id, &targets, by, at)
        .await?;
    let hold = summary(tx, ctx, id).await?;
    if hold.targets > MAX_HOLD_TARGETS as u64 {
        return Err(too_many());
    }
    let partly_deleted = partly_deleted(tx, ctx, &added).await?;
    Ok(HoldChange {
        hold,
        added,
        partly_deleted,
    })
}

/// The stored target `on` stands for, which must be the tenant's.
async fn resolve(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    on: HoldOn,
) -> Result<HoldTarget, AppError> {
    let tenant = ctx.tenant;
    match on {
        HoldOn::Node(id) => {
            let node = tx.tree().get(tenant, id).await?;
            Ok(HoldTarget::of_node(&node.ok_or_else(AppError::not_found)?)?)
        }
        HoldOn::Drive(id) => {
            let drive = tx.drives().get(tenant, id).await?;
            Ok(HoldTarget::Drive(
                drive.ok_or_else(AppError::not_found)?.root,
            ))
        }
        HoldOn::User(user) => {
            if tx.members().find(tenant, &user).await?.is_none() {
                return Err(AppError::new(
                    ErrorCode::InvalidSubject,
                    "the user never signed in to this organization",
                ));
            }
            Ok(HoldTarget::User(user))
        }
    }
}

/// The targets a permanent delete in parts had started on, a user's through their personal
/// drive.
async fn partly_deleted(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    targets: &[HoldTarget],
) -> Result<Vec<HoldTarget>, AppError> {
    let mut places = Vec::with_capacity(targets.len());
    for target in targets {
        let place = match (target.node(), target.user()) {
            (Some(node), _) => Some(node),
            (None, Some(user)) => tx
                .drives()
                .personal(ctx.tenant, user)
                .await?
                .map(|drive| drive.root),
            (None, None) => None,
        };
        places.extend(place.map(|node| (node, target)));
    }
    let nodes: Vec<NodeId> = places.iter().map(|(node, _)| *node).collect();
    let partly = tx.legal_holds().partly_deleted(ctx.tenant, &nodes).await?;
    Ok(places
        .into_iter()
        .filter(|(node, _)| partly.contains(node))
        .map(|(_, target)| target.clone())
        .collect())
}

/// Targets as an event carries them: what a recheck after a restore places the hold on again
/// (R18).
fn described(targets: &[HoldTarget]) -> Value {
    let one = |target: &HoldTarget| {
        let id = match (target.node(), target.user()) {
            (Some(node), _) => node.to_string(),
            (None, user) => user.map(|u| u.as_str().to_owned()).unwrap_or_default(),
        };
        json!({ "kind": target.kind().as_str(), "id": id })
    };
    targets.iter().map(one).collect()
}
