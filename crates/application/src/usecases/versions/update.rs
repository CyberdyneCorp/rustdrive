//! Label a version or mark it keep-forever.

use rustdrive_domain::{Access, EventKind, NewEvent, Node, Scope, Version};

use super::{VersionRef, VersionView, ensure_live, load_file, load_version};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::usecases::{Services, access};

/// Longest label, in characters.
pub const MAX_LABEL_LEN: usize = 255;

/// What to change; `None` leaves a property as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateVersion {
    /// An empty string clears the label.
    pub label: Option<String>,
    pub keep_forever: Option<bool>,
}

/// Applies `change` to a version and records `version.updated` with the changed fields. A
/// change that changes nothing writes nothing.
///
/// Fails with `not_found` if the caller cannot read the file, `forbidden` without write access,
/// `invalid_request` for a label that is too long or has control characters, and `conflict`
/// while the file is in the trash.
pub async fn update_version(
    s: &Services,
    ctx: &RequestContext,
    target: VersionRef,
    change: UpdateVersion,
) -> Result<VersionView, AppError> {
    ctx.require_scope(Scope::Write)?;
    let label = change.label.map(parse_label).transpose()?;
    access::authorize_node(s, ctx, target.file, Access::Write).await?;

    let mut tx = s.uow.begin().await?;
    let node = load_file(tx.as_mut(), ctx.tenant, target.file, true).await?;
    ensure_live(&node)?;
    let old = load_version(tx.as_mut(), &node, target.version).await?;
    let new = Version {
        label: label.unwrap_or_else(|| old.label.clone()),
        keep_forever: change.keep_forever.unwrap_or(old.keep_forever),
        ..old.clone()
    };
    if new == old {
        return Ok(VersionView::of(&node, new));
    }
    tx.versions().update(&new).await?;
    let event = updated_event(ctx, &node, &old, &new);
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(VersionView::of(&node, new))
}

/// `version.updated` with the fields that changed, as `{"old", "new"}` pairs.
fn updated_event(ctx: &RequestContext, node: &Node, old: &Version, new: &Version) -> NewEvent {
    let mut event = NewEvent::new(
        ctx.tenant,
        EventKind::VersionUpdated,
        Some(ctx.subject.clone()),
    )
    .node(node)
    .field("version", new.id.to_string())
    .field("number", new.number);
    if old.label != new.label {
        event = event.change("label", old.label.clone(), new.label.clone());
    }
    if old.keep_forever != new.keep_forever {
        event = event.change("keep_forever", old.keep_forever, new.keep_forever);
    }
    event
}

/// The label to store: `None` clears it.
fn parse_label(label: String) -> Result<Option<String>, AppError> {
    if label.chars().count() > MAX_LABEL_LEN {
        return Err(AppError::invalid(format!(
            "a label has at most {MAX_LABEL_LEN} characters"
        )));
    }
    if label.chars().any(char::is_control) {
        return Err(AppError::invalid(
            "a label cannot contain control characters",
        ));
    }
    Ok((!label.is_empty()).then_some(label))
}
