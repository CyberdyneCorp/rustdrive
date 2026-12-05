//! `search_files`: phase 3's search use case (decision C8), newest change first, at most
//! [`MAX_PAGE_SIZE`] results per page. Only nodes the caller can read now are returned, and no
//! total is ever computed, so unreadable matches cannot be counted. The cursor is a signed page
//! token bound to the tenant and the query.

use rustdrive_application::RequestContext;
use rustdrive_application::ports::SearchOrder;
use rustdrive_application::usecases::search::{SearchFiles, search_files};
use serde::Serialize;

use super::{NodeSummary, ToolResult, app_error, to_value};
use crate::McpState;
use crate::inputs::SearchFilesInput;

/// Largest page, and the default (decision C8).
pub const MAX_PAGE_SIZE: u16 = 50;
/// The listing a search cursor is bound to.
const OPERATION: &str = "mcp.search_files";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchPage {
    files: Vec<NodeSummary>,
    /// Absent once the search is exhausted. A page may be short, even empty, while present.
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<String>,
}

pub(super) async fn run(
    state: &McpState,
    ctx: &RequestContext,
    input: SearchFilesInput,
) -> ToolResult {
    let now = state.services.clock.now();
    let params = [("q", input.query.as_str())];
    let tokens = &state.page_tokens;
    let after = input
        .cursor
        .as_deref()
        .map(|token| tokens.verify(ctx.tenant, OPERATION, &params, token, now))
        .transpose()
        .map_err(|e| app_error(&e))?;
    let cmd = SearchFiles {
        query: input.query.clone(),
        order: SearchOrder::default(),
        after,
        page_size: input
            .page_size
            .unwrap_or(MAX_PAGE_SIZE)
            .clamp(1, MAX_PAGE_SIZE),
    };
    let page = search_files(&state.services, ctx, cmd)
        .await
        .map_err(|e| app_error(&e))?;
    let next_cursor = page
        .next
        .as_ref()
        .map(|cursor| tokens.sign(ctx.tenant, OPERATION, &params, cursor, now))
        .transpose()
        .map_err(|e| app_error(&e))?;
    to_value(&SearchPage {
        files: NodeSummary::of_views(&page.items),
        next_cursor,
    })
}
