//! `move`: a new parent, a new name, or both, through the use case of `PATCH /v1/files/{id}`.
//! It checks write access on the node, its folder and the destination; a denied move changes
//! nothing. There is no `If-Match` here: the use case still refuses a move raced by another.

use rustdrive_application::usecases::tree::{self as uc, UpdateNode};
use rustdrive_application::{AppError, RequestContext};
use rustdrive_domain::NodeId;
use serde_json::json;

use super::{NodeSummary, ToolResult, app_error};
use crate::McpState;
use crate::inputs::MoveInput;

pub(super) async fn run(state: &McpState, ctx: &RequestContext, input: MoveInput) -> ToolResult {
    let cmd = command(input).map_err(|e| app_error(&e))?;
    let view = uc::update_node(&state.services, ctx, cmd, |_| Ok(()))
        .await
        .map_err(|e| app_error(&e))?;
    Ok(json!({ "file": NodeSummary::of(&view.node) }))
}

/// The update a move makes; `invalid_request` when it changes nothing.
fn command(input: MoveInput) -> Result<UpdateNode, AppError> {
    if input.new_parent_id.is_none() && input.new_name.is_none() {
        return Err(AppError::invalid("give newParentId, newName or both"));
    }
    Ok(UpdateNode {
        parent: input.new_parent_id.map(NodeId::from_uuid),
        name: input.new_name,
        ..UpdateNode::new(NodeId::from_uuid(input.node_id))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_application::ErrorCode;
    use uuid::Uuid;

    #[test]
    fn a_move_must_change_something() {
        let input = MoveInput {
            node_id: Uuid::nil(),
            new_parent_id: None,
            new_name: None,
        };
        let err = command(input).err().map(|e| e.code());
        assert_eq!(err, Some(ErrorCode::InvalidRequest));
    }

    #[test]
    fn only_the_parent_and_the_name_change() {
        let input = MoveInput {
            node_id: Uuid::from_u128(1),
            new_parent_id: Some(Uuid::from_u128(2)),
            new_name: Some("b.txt".into()),
        };
        let cmd = command(input).ok();
        let cmd = cmd.as_ref();
        assert_eq!(
            cmd.and_then(|c| c.parent),
            Some(NodeId::from_uuid(Uuid::from_u128(2)))
        );
        assert_eq!(cmd.and_then(|c| c.name.as_deref()), Some("b.txt"));
        assert_eq!(cmd.and_then(|c| c.starred), None);
        assert_eq!(cmd.and_then(|c| c.confidential), None);
        assert_eq!(cmd.and_then(|c| c.description.as_deref()), None);
    }
}
