//! `list_folder`: one page of a folder's readable children through the listing use case
//! (decision C8), folders first, then by name. Without `folderId` it lists the root of the
//! caller's personal drive. The cursor is a signed page token bound to the tenant and the
//! folder.

use rustdrive_application::ports::page::{Page, PageRequest};
use rustdrive_application::ports::tree_repo::ChildQuery;
use rustdrive_application::usecases::drives::list_drives;
use rustdrive_application::usecases::tree::{ListChildren, NodeView, list_children};
use rustdrive_application::{AppError, RequestContext};
use rustdrive_domain::NodeId;
use serde::Serialize;

use super::{NodeSummary, ToolResult, app_error, to_value};
use crate::McpState;
use crate::inputs::ListFolderInput;

/// Children per page without `pageSize`.
pub const DEFAULT_PAGE_SIZE: u16 = 100;
/// The listing a cursor is bound to.
const OPERATION: &str = "mcp.list_folder";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FolderPage {
    pub folder_id: uuid::Uuid,
    pub children: Vec<NodeSummary>,
    /// Absent on the last page. A page may be short, even empty, while present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

pub(super) async fn run(
    state: &McpState,
    ctx: &RequestContext,
    input: ListFolderInput,
) -> ToolResult {
    let folder = match input.folder_id {
        Some(id) => NodeId::from_uuid(id),
        None => personal_root(state, ctx).await.map_err(|e| app_error(&e))?,
    };
    let size = input.page_size.unwrap_or(DEFAULT_PAGE_SIZE);
    let page = folder_page(state, ctx, folder, size, input.cursor.as_deref())
        .await
        .map_err(|e| app_error(&e))?;
    to_value(&page)
}

/// One page of `folder`'s readable children after the cursor `token` (the first without one).
pub(crate) async fn folder_page(
    state: &McpState,
    ctx: &RequestContext,
    folder: NodeId,
    size: u16,
    token: Option<&str>,
) -> Result<FolderPage, AppError> {
    let now = state.services.clock.now();
    let folder_param = folder.to_string();
    let params = [("folderId", folder_param.as_str())];
    let tokens = &state.page_tokens;
    let after = token
        .map(|t| tokens.verify(ctx.tenant, OPERATION, &params, t, now))
        .transpose()?;
    let page = match after {
        Some(cursor) => PageRequest::after(cursor, size),
        None => PageRequest::first(size),
    };
    let cmd = ListChildren {
        parent: folder,
        query: ChildQuery::default(),
        page,
    };
    let Page { items, next } = list_children(&state.services, ctx, cmd).await?;
    let next_cursor = next
        .as_ref()
        .map(|cursor| tokens.sign(ctx.tenant, OPERATION, &params, cursor, now))
        .transpose()?;
    Ok(FolderPage {
        folder_id: folder.as_uuid(),
        children: NodeSummary::of_views(&items as &[NodeView]),
        next_cursor,
    })
}

/// The root folder of the caller's personal drive; guests have none (decision A12).
async fn personal_root(state: &McpState, ctx: &RequestContext) -> Result<NodeId, AppError> {
    let drives = list_drives(&state.services, ctx).await?;
    drives
        .iter()
        .find(|view| view.drive.is_personal_of(&ctx.subject))
        .map(|view| view.drive.root)
        .ok_or_else(|| AppError::invalid("you have no personal drive; pass `folderId`"))
}
