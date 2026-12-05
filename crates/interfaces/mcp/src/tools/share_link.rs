//! `create_share_link`: a link anyone holding it can open, through the use case of
//! `POST /v1/files/{id}/links`. It needs `manage` on the node. The answer carries the link's
//! URL, which holds its secret token; the server keeps only the token's hash.

use rustdrive_application::RequestContext;
use rustdrive_application::usecases::links::{self as uc, CreateLink};
use rustdrive_domain::{LinkRole, NodeId};
use serde_json::json;
use time::format_description::well_known::Rfc3339;

use super::{ToolResult, app_error, expiry, sharing_ctx};
use crate::McpState;
use crate::inputs::{self, CreateShareLinkInput};

pub(super) async fn run(
    state: &McpState,
    ctx: &RequestContext,
    input: CreateShareLinkInput,
) -> ToolResult {
    let ctx = sharing_ctx(ctx)?;
    let cmd = CreateLink {
        node: NodeId::from_uuid(input.node_id),
        role: role(input.role),
        expires_at: expiry(state.services.clock.now(), input.expires_in_days)?,
        password: input.password,
        max_downloads: input.max_downloads,
    };
    let created = uc::create_link(&state.services, &ctx, cmd)
        .await
        .map_err(|e| app_error(&e))?;
    let link = created.link;
    Ok(json!({
        "linkId": link.id.as_uuid(),
        "nodeId": link.node.as_uuid(),
        "url": created.url,
        "role": link.role.as_str(),
        "expiresAt": link.expires_at.and_then(|at| at.format(&Rfc3339).ok()),
        "maxDownloads": link.max_downloads,
        "passwordProtected": link.password_hash.is_some(),
    }))
}

fn role(role: inputs::LinkRole) -> LinkRole {
    match role {
        inputs::LinkRole::View => LinkRole::View,
        inputs::LinkRole::Comment => LinkRole::Comment,
        inputs::LinkRole::Edit => LinkRole::Edit,
    }
}
