//! "Shared with me" (task 4.5, design D-2.5).
//!
//! The `share_index` rows of the caller, of every group they belong to and of their
//! organization, newest share first. Each batch of rows is confirmed with one access check of
//! its nodes, so a revoked grant, a node in the trash or in quarantine, or a grant the graph no
//! longer honours drops out; nodes of the caller's own personal drive are left out. The rows and
//! nodes are read in read transactions at the request's consistency, so they may come from a
//! replica (phase 7, decision S7); the access check reads the primary. A request
//! reads at most [`MAX_LOOKUP_RESULTS`] candidate rows and then answers `truncated` with a page
//! token to continue from.
//!
//! The graph's `lookup_resources` is never used: it is not tenant-scoped, and a group or
//! organization grant on a folder with more than 10,000 descendants makes its walk answer 503.

use std::collections::{BTreeSet, HashMap};

use rustdrive_domain::rebac::{MAX_BULK_CHECKS, MAX_LOOKUP_RESULTS};
use rustdrive_domain::{DriveId, Node, NodeId, Scope, ShareRole, Subject, SubjectId, SubjectKind};

use crate::consistency;
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::ShareEntry;
use crate::ports::page::{PageCursor, PageRequest};
use crate::usecases::Services;
use crate::usecases::subjects::subjects_of;

/// One node shared with the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedNode {
    pub node: Node,
    /// Starred by the caller.
    pub starred: bool,
    /// The role this share gives.
    pub role: ShareRole,
    /// Shared with the caller directly, with one of their groups, or with the organization.
    pub via: SubjectKind,
    pub shared_by: SubjectId,
    pub shared_at: rustdrive_domain::Timestamp,
}

/// One page of shared nodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedPage {
    pub items: Vec<SharedNode>,
    /// The request stopped after [`MAX_LOOKUP_RESULTS`] candidate rows; `next` continues.
    pub truncated: bool,
    pub next: Option<PageCursor>,
}

/// Who the caller is in the share index, and what to leave out.
struct Reader {
    subjects: Vec<Subject>,
    own_drive: Option<DriveId>,
}

/// The nodes shared with the caller, newest share first.
pub async fn shared_with_me(
    s: &Services,
    ctx: &RequestContext,
    page: &PageRequest,
) -> Result<SharedPage, AppError> {
    ctx.require_scope(Scope::Read)?;
    let reader = reader(s, ctx).await?;
    let mut out = SharedPage {
        items: Vec::new(),
        truncated: false,
        next: page.after.clone(),
    };
    let mut seen = BTreeSet::new();
    let mut read = 0;
    loop {
        let wanted = page.limit_usize().saturating_sub(out.items.len());
        let budget = MAX_LOOKUP_RESULTS - read;
        let limit = wanted.min(budget).min(MAX_BULK_CHECKS);
        let (entries, next) = batch(s, ctx, &reader.subjects, out.next.take(), limit).await?;
        read += entries.len();
        out.next = next;
        let shared = confirm(s, ctx, &reader, entries, &mut seen).await?;
        out.items.extend(shared);
        if out.next.is_none() || out.items.len() >= page.limit_usize() {
            return Ok(out);
        }
        if read >= MAX_LOOKUP_RESULTS {
            out.truncated = true;
            return Ok(out);
        }
    }
}

async fn reader(s: &Services, ctx: &RequestContext) -> Result<Reader, AppError> {
    let mut read = s.uow.begin_read(consistency::current()).await?;
    let subjects = subjects_of(read.repos(), ctx).await?;
    let own_drive = read
        .repos()
        .drives()
        .personal(ctx.tenant, &ctx.subject)
        .await?;
    Ok(Reader {
        subjects,
        own_drive: own_drive.map(|d| d.id),
    })
}

/// The next `limit` index rows after `after`, with their nodes (`None`: gone, quarantined),
/// read in one query.
async fn batch(
    s: &Services,
    ctx: &RequestContext,
    subjects: &[Subject],
    after: Option<PageCursor>,
    limit: usize,
) -> Result<(Vec<(ShareEntry, Option<Node>)>, Option<PageCursor>), AppError> {
    let limit = u16::try_from(limit).unwrap_or(u16::MAX);
    let request = match after {
        Some(cursor) => PageRequest::after(cursor, limit),
        None => PageRequest::first(limit),
    };
    let mut read = s.uow.begin_read(consistency::current()).await?;
    let page = read
        .repos()
        .share_index()
        .list_for(ctx.tenant, subjects, &request)
        .await?;
    let ids: Vec<NodeId> = page.items.iter().map(|e| e.node).collect();
    let nodes: HashMap<NodeId, Node> = read
        .repos()
        .tree()
        .get_many(ctx.tenant, &ids)
        .await?
        .into_iter()
        .map(|n| (n.id, n))
        .collect();
    let out = page
        .items
        .into_iter()
        .map(|entry| {
            let node = nodes.get(&entry.node).cloned();
            (entry, node)
        })
        .collect();
    Ok((out, page.next))
}

/// The rows whose node the caller can still read, outside their own drive and the trash, each
/// node once. One access check covers the batch; it runs outside any transaction.
async fn confirm(
    s: &Services,
    ctx: &RequestContext,
    reader: &Reader,
    entries: Vec<(ShareEntry, Option<Node>)>,
    seen: &mut BTreeSet<NodeId>,
) -> Result<Vec<SharedNode>, AppError> {
    let candidates: Vec<(ShareEntry, Node)> = entries
        .into_iter()
        .filter_map(|(entry, node)| node.map(|n| (entry, n)))
        .filter(|(_, node)| !node.is_trashed() && Some(node.drive) != reader.own_drive)
        .filter(|(_, node)| seen.insert(node.id))
        .collect();
    let ids: Vec<NodeId> = candidates.iter().map(|(_, n)| n.id).collect();
    let access = s.authz.nodes_access(ctx, &ids).await?;
    let starred = starred(s, ctx, &ids).await?;
    Ok(candidates
        .into_iter()
        .zip(access)
        .filter(|(_, level)| level.is_some())
        .map(|((entry, node), _)| SharedNode {
            starred: starred.contains(&node.id),
            node,
            role: entry.role,
            via: entry.subject.kind(),
            shared_by: entry.shared_by,
            shared_at: entry.shared_at,
        })
        .collect())
}

async fn starred(
    s: &Services,
    ctx: &RequestContext,
    ids: &[NodeId],
) -> Result<BTreeSet<NodeId>, AppError> {
    if ids.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut read = s.uow.begin_read(consistency::current()).await?;
    let starred = read
        .repos()
        .stars()
        .starred_among(ctx.tenant, &ctx.subject, ids)
        .await?;
    Ok(starred.into_iter().collect())
}
