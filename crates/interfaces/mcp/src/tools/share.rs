//! `share`: a role on a node for a user, a group or the organization, through the use case of
//! `POST /v1/files/{id}/permissions`. It needs `manage` on the node; the grant is in force
//! when the tool answers (the relationship reached the graph), else nothing is kept.

use rustdrive_application::usecases::access;
use rustdrive_application::usecases::sharing::grants::{self as uc, NewGrant};
use rustdrive_application::{AppError, ErrorCode, RequestContext};
use rustdrive_domain::{Access, GroupId, NodeId, OrgId, ShareRole, Subject, SubjectId};
use serde_json::json;
use uuid::Uuid;

use super::{ToolResult, app_error, sharing_ctx};
use crate::McpState;
use crate::inputs::{self, ShareInput, SubjectKind};

pub(super) async fn run(state: &McpState, ctx: &RequestContext, input: ShareInput) -> ToolResult {
    let ctx = sharing_ctx(ctx)?;
    let node = NodeId::from_uuid(input.node_id);
    let subject = match subject(input.subject_type, input.subject_id) {
        Ok(subject) => subject,
        Err(invalid) => {
            // As in REST: who may not manage the node learns nothing from the arguments.
            access::authorize_node(&state.services, &ctx, node, Access::Manage)
                .await
                .map_err(|e| app_error(&e))?;
            return Err(app_error(&invalid));
        }
    };
    let cmd = NewGrant {
        node,
        subject,
        role: role(input.role),
    };
    let grant = uc::grant(&state.services, &ctx, cmd)
        .await
        .map_err(|e| app_error(&e))?;
    Ok(json!({
        "permissionId": grant.id.as_uuid(),
        "nodeId": grant.node.as_uuid(),
        "subjectType": grant.subject.kind().as_str(),
        "subjectId": grant.subject.id_text(),
        "role": grant.role.as_str(),
    }))
}

fn subject(kind: SubjectKind, id: String) -> Result<Subject, AppError> {
    Ok(match kind {
        SubjectKind::User => Subject::User(SubjectId::new(id)),
        SubjectKind::Group => {
            let id = Uuid::parse_str(&id).map_err(|_| {
                AppError::new(ErrorCode::InvalidSubject, "a group is named by its UUID")
            })?;
            Subject::Group(GroupId::from_uuid(id))
        }
        SubjectKind::Org => Subject::Org(OrgId::new(id)),
    })
}

fn role(role: inputs::ShareRole) -> ShareRole {
    match role {
        inputs::ShareRole::Viewer => ShareRole::Viewer,
        inputs::ShareRole::Commenter => ShareRole::Commenter,
        inputs::ShareRole::Editor => ShareRole::Editor,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_is_named_by_its_uuid() {
        let err = subject(SubjectKind::Group, "editors".into()).err();
        assert_eq!(err.map(|e| e.code()), Some(ErrorCode::InvalidSubject));
        let id = Uuid::from_u128(7);
        let group = subject(SubjectKind::Group, id.to_string()).ok();
        assert_eq!(group, Some(Subject::Group(GroupId::from_uuid(id))));
    }

    #[test]
    fn users_and_the_organization_keep_their_names() {
        let user = subject(SubjectKind::User, "bob".into()).ok();
        assert_eq!(user, Some(Subject::User(SubjectId::new("bob"))));
        let org = subject(SubjectKind::Org, "acme".into()).ok();
        assert_eq!(org, Some(Subject::Org(OrgId::new("acme"))));
    }

    #[test]
    fn no_tool_grants_ownership() {
        // Ownership moves by transfer only; the input type has no owner role.
        for asked in [
            inputs::ShareRole::Viewer,
            inputs::ShareRole::Commenter,
            inputs::ShareRole::Editor,
        ] {
            assert_ne!(role(asked), ShareRole::Owner);
        }
    }
}
