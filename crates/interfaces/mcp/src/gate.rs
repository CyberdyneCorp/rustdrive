//! The scope gate (decisions D-4b.1, C4 and C5): the tool list shows only the tools the
//! token's scopes allow, and every call is checked again, since a client may call a tool it was
//! not shown.
//!
//! A call outside the token's scopes runs nothing: it writes the hidden, audited event
//! `mcp.tool_denied` (tool, required scope, reason) and answers an `insufficient_scope` tool
//! error. ReBAC is not the gate's business: the use cases check every node through
//! `AuthzPort` (D5) and record their own `authz.denied`.

use rmcp::model::{CallToolResult, Tool};
use rustdrive_application::{ErrorCode, RequestContext, Services};
use rustdrive_domain::{EventKind, NewEvent};

use crate::catalog::{CATALOG, ToolSpec};
use crate::tools::error_result;

/// The reason `mcp.tool_denied` records for a call outside the token's scopes.
pub const REASON_SCOPE: &str = "insufficient_scope";

/// The tools `ctx`'s token may call, in catalog order.
pub fn visible_tools(ctx: &RequestContext) -> Vec<Tool> {
    CATALOG
        .iter()
        .filter(|spec| ctx.has_scope(spec.scope))
        .map(ToolSpec::tool)
        .collect()
}

/// Admits a call of `spec` by `ctx`, or answers the tool error that refuses it after
/// recording the denial. The call is refused even when the denial cannot be recorded.
pub async fn admit(
    services: &Services,
    ctx: &RequestContext,
    spec: &ToolSpec,
) -> Result<(), CallToolResult> {
    if ctx.has_scope(spec.scope) {
        return Ok(());
    }
    let scope = spec.scope.as_str();
    if let Err(err) = record_denial(services, ctx, spec).await {
        tracing::warn!(error = %err, tool = spec.name, "mcp.tool_denied was not recorded");
    }
    Err(error_result(
        ErrorCode::InsufficientScope,
        &format!(
            "`{}` needs the `{scope}` scope, which your token lacks",
            spec.name
        ),
    ))
}

async fn record_denial(
    services: &Services,
    ctx: &RequestContext,
    spec: &ToolSpec,
) -> Result<(), rustdrive_application::AppError> {
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::McpToolDenied,
        Some(ctx.subject.clone()),
    )
    .field("tool", spec.name)
    .field("scope", spec.scope.as_str())
    .field("reason", REASON_SCOPE);
    let mut tx = services.uow.begin().await?;
    tx.events().append(&event).await?;
    tx.commit().await
}
