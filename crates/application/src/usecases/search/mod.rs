//! Search: scope, candidate batches, `readable_nodes` confirmation, the batch cap and the page
//! token (W3-SEARCH, task 6.4; design D-3.4, decision C8).
//!
//! [`search_files`] answers one page of `GET /v1/files?q=`:
//!
//! 1. The query is parsed first (400 `invalid_query` with the offset of the error).
//! 2. The caller's [`SearchScope`] is built before any candidate is read ([`scope`]): the drives
//!    they read (`AuthzPort::readable_drives`), plus the nodes shared with them, their groups or
//!    their organization (`share_index`, at most `search.max_share_roots` rows, newest first)
//!    that lie outside those drives. A caller with an empty scope gets an empty page without a
//!    query.
//! 3. Candidates come from the [`SearchIndex`] inside that scope, `search.batch_size` at a time
//!    in the requested order, and confirmed with `AuthzPort::readable_nodes` before they are
//!    shown: first as many as the page still needs, then the rest of the batch if some of those
//!    were unreadable. So a grant revoked since the scope was read still hides its nodes. An
//!    undetermined answer of the graph fails the request (503); it never hides or shows a node.
//! 4. The page ends when it is full, when the candidates run out, or after
//!    `search.max_batches` batches: then it may be short, even empty, and still carry a cursor
//!    after the last candidate examined. Only a missing cursor ends a search.
//!
//! No total is ever computed or returned, so unreadable matches cannot be counted.
//!
//! [`SearchIndex`]: crate::ports::SearchIndex
//! [`SearchScope`]: crate::ports::SearchScope

mod expand;
mod pages;
mod scope;

#[cfg(test)]
mod tests;

pub use expand::labels_of;

use rustdrive_domain::{FilterAst, Scope};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::page::{Page, PageCursor};
use crate::ports::{SearchCursor, SearchOrder};
use crate::usecases::Services;
use crate::usecases::tree::NodeView;

/// Results per page when the client sends no `pageSize` (decision C9).
pub const DEFAULT_PAGE_SIZE: u16 = 50;
/// Largest `pageSize` a search accepts.
pub const MAX_PAGE_SIZE: u16 = 100;

/// The `search` config section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchSettings {
    /// Candidates read per batch, confirmed by at most two rounds of `readable_nodes`.
    pub batch_size: u32,
    /// Batches per request before a partial page and a token are returned.
    pub max_batches: u32,
    /// Most share roots in a caller's search scope (as for shared-with-me).
    pub max_share_roots: u32,
}

impl Default for SearchSettings {
    fn default() -> Self {
        Self {
            batch_size: 200,
            max_batches: 5,
            max_share_roots: 10_000,
        }
    }
}

/// One page of a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchFiles {
    /// The filter expression (`q`).
    pub query: String,
    pub order: SearchOrder,
    /// Where the previous page stopped: the cursor this use case returned, unchanged (the
    /// interface signs it and binds it to `query` and `order`).
    pub after: Option<PageCursor>,
    /// Results wanted, clamped to 1..=[`MAX_PAGE_SIZE`].
    pub page_size: u16,
}

/// One page of the nodes the caller can read that `cmd.query` matches, in `cmd.order`; see
/// the module documentation.
pub async fn search_files(
    s: &Services,
    ctx: &RequestContext,
    cmd: SearchFiles,
) -> Result<Page<NodeView>, AppError> {
    ctx.require_scope(Scope::Read)?;
    let filter = FilterAst::parse(&cmd.query)?;
    let after = cmd
        .after
        .as_ref()
        .map(|cursor| SearchCursor::decode(&cursor.0, cmd.order.key))
        .transpose()?;
    let scope = scope::search_scope(s, ctx).await?;
    if scope.is_empty() {
        return Ok(Page::last(Vec::new()));
    }
    let search = pages::Search {
        scope: &scope,
        filter: &filter,
        order: cmd.order,
        limit: usize::from(cmd.page_size.clamp(1, MAX_PAGE_SIZE)),
    };
    let found = pages::collect(s, ctx, &search, after).await?;
    let mut tx = s.uow.begin().await?;
    let items = crate::usecases::tree::with_stars(tx.as_mut(), ctx, found.items).await?;
    tx.rollback().await?;
    Ok(Page {
        items,
        next: found.next.map(|cursor| PageCursor(cursor.encode())),
    })
}
