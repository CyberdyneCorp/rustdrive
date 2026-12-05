//! The caller's search scope (design D-3.4 step 1, decision C8).

use std::collections::{BTreeSet, HashSet};

use rustdrive_domain::{DriveId, NodeId, Subject};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::SearchScope;
use crate::ports::page::{PageCursor, PageRequest};
use crate::usecases::Services;
use crate::usecases::subjects::subjects_of;

/// Share-index rows read per query while collecting the share roots.
const ROOTS_PAGE: u16 = 1_000;

/// Every drive the caller reads, and the share roots outside them.
///
/// The share roots are the nodes of the newest `search.max_share_roots` `share_index` rows of
/// the caller, their groups and their organization; a node shared with several of them counts
/// once per row. Roots inside a readable drive, gone or quarantined are left out: the drive
/// already covers the first, and the others cannot be read.
pub(super) async fn search_scope(
    s: &Services,
    ctx: &RequestContext,
) -> Result<SearchScope, AppError> {
    let drives: Vec<DriveId> = s
        .authz
        .readable_drives(ctx)
        .await?
        .into_iter()
        .map(|(drive, _)| drive)
        .collect();
    let max_rows = usize::try_from(s.settings.search.max_share_roots).unwrap_or(usize::MAX);
    let shared = share_roots(s, ctx, max_rows).await?;
    let roots = outside(s, ctx, &drives, shared).await?;
    Ok(SearchScope {
        tenant: ctx.tenant,
        caller: ctx.subject.clone(),
        drives,
        roots,
    })
}

/// The distinct nodes of the caller's first `max_rows` share-index rows.
async fn share_roots(
    s: &Services,
    ctx: &RequestContext,
    max_rows: usize,
) -> Result<Vec<NodeId>, AppError> {
    let mut tx = s.uow.begin().await?;
    let subjects: Vec<Subject> = subjects_of(tx.as_mut(), ctx).await?;
    let mut roots = Vec::new();
    let mut seen = HashSet::new();
    let mut read = 0;
    let mut after: Option<PageCursor> = None;
    while read < max_rows {
        let limit = u16::try_from(max_rows - read).map_or(ROOTS_PAGE, |l| l.min(ROOTS_PAGE));
        let request = PageRequest { after, limit };
        let page = tx
            .share_index()
            .list_for(ctx.tenant, &subjects, &request)
            .await?;
        read += page.items.len();
        let fresh = page.items.into_iter().map(|e| e.node);
        roots.extend(fresh.filter(|node| seen.insert(*node)));
        match page.next {
            Some(cursor) => after = Some(cursor),
            None => break,
        }
    }
    tx.rollback().await?;
    Ok(roots)
}

/// The `roots` that exist, are not quarantined, and lie outside `drives`.
async fn outside(
    s: &Services,
    ctx: &RequestContext,
    drives: &[DriveId],
    roots: Vec<NodeId>,
) -> Result<Vec<NodeId>, AppError> {
    if roots.is_empty() {
        return Ok(roots);
    }
    let drives: BTreeSet<DriveId> = drives.iter().copied().collect();
    let mut tx = s.uow.begin().await?;
    let nodes = tx.tree().get_many(ctx.tenant, &roots).await?;
    tx.rollback().await?;
    Ok(nodes
        .into_iter()
        .filter(|node| !drives.contains(&node.drive))
        .map(|node| node.id)
        .collect())
}
