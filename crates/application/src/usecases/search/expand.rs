//! The `labels` expansion of get, listing and search (decision C10).

use std::collections::BTreeMap;

use rustdrive_domain::{Label, NodeId, Scope};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::usecases::Services;

/// The labels of each of `nodes`, by lowercase name, in one read: the `fields=labels`
/// expansion of a page. Nodes without labels are absent from the map.
///
/// `nodes` must come from a use case that already returned them to the caller (`get_node`,
/// `list_children`, [`search_files`](super::search_files)), so they are known to be readable;
/// this function checks nothing else.
pub async fn labels_of(
    s: &Services,
    ctx: &RequestContext,
    nodes: &[NodeId],
) -> Result<BTreeMap<NodeId, Vec<Label>>, AppError> {
    ctx.require_scope(Scope::Read)?;
    if nodes.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut tx = s.uow.begin().await?;
    let labels = tx.labels().labels_of(ctx.tenant, nodes).await?;
    tx.rollback().await?;
    Ok(labels)
}
