//! The candidate loop of one search page (design D-3.4 steps 2 to 5).

use rustdrive_domain::{FilterAst, Node};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::{SearchCursor, SearchOrder, SearchScope};
use crate::usecases::Services;

/// What one page searches for.
pub(super) struct Search<'a> {
    pub scope: &'a SearchScope,
    pub filter: &'a FilterAst,
    pub order: SearchOrder,
    /// Results wanted on the page.
    pub limit: usize,
}

/// The readable results of one page, and where the next page starts.
pub(super) struct Found {
    pub items: Vec<Node>,
    /// After the last candidate examined; `None` when no candidate is left.
    pub next: Option<SearchCursor>,
}

/// Reads candidates after `after`, a batch at a time, confirms them with `readable_nodes`, and
/// keeps the readable ones until the page is full, the candidates run out, or
/// `search.max_batches` batches were read.
///
/// Each batch is confirmed in two steps: as many candidates as the page still needs, then the
/// rest if some of those were unreadable. A caller who reads every match, such as the drive's
/// owner, thus pays for one page of checks, not for the whole batch.
pub(super) async fn collect(
    s: &Services,
    ctx: &RequestContext,
    search: &Search<'_>,
    mut after: Option<SearchCursor>,
) -> Result<Found, AppError> {
    let settings = s.settings.search;
    let batch_size = usize::try_from(settings.batch_size).unwrap_or(usize::MAX);
    let mut page = Page::new(search);
    for _ in 0..settings.max_batches.max(1) {
        let batch = s
            .search
            .candidates(
                search.scope,
                search.filter,
                search.order,
                after.as_ref(),
                batch_size,
            )
            .await?;
        let more = batch.len() >= batch_size;
        let mut readable = s
            .authz
            .readable_nodes(ctx, &batch[..page.missing().min(batch.len())])
            .await?;
        let unreadable = readable.iter().any(|ok| !ok);
        if unreadable && readable.len() < batch.len() {
            let rest = &batch[readable.len()..];
            readable.extend(s.authz.readable_nodes(ctx, rest).await?);
        }
        after = page.take(batch, &readable, more);
        if after.is_none() || page.is_full() {
            break;
        }
    }
    Ok(Found {
        items: page.items,
        next: after,
    })
}

/// The readable results collected so far.
struct Page {
    items: Vec<Node>,
    limit: usize,
    order: SearchOrder,
}

impl Page {
    fn new(search: &Search<'_>) -> Self {
        Self {
            items: Vec::with_capacity(search.limit),
            limit: search.limit,
            order: search.order,
        }
    }

    fn is_full(&self) -> bool {
        self.items.len() >= self.limit
    }

    /// Results still wanted.
    fn missing(&self) -> usize {
        self.limit.saturating_sub(self.items.len())
    }

    /// Keeps the readable nodes of `batch` until the page is full. Returns where the search
    /// continues: after the last candidate examined, or `None` when none is left (`more` tells
    /// whether candidates may follow the batch).
    fn take(&mut self, batch: Vec<Node>, readable: &[bool], more: bool) -> Option<SearchCursor> {
        let last = batch.len().saturating_sub(1);
        let mut examined = None;
        for (i, (node, ok)) in batch.into_iter().zip(readable).enumerate() {
            examined = Some(SearchCursor::of(&node, self.order.key));
            if *ok {
                self.items.push(node);
            }
            if self.is_full() && i < last {
                return examined;
            }
        }
        examined.filter(|_| more)
    }
}
