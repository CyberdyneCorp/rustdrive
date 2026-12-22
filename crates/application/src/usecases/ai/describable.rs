//! Which files of a page the caller may have described (`canDescribe`, AI18): what decides
//! whether a client offers the action. Asking checks everything again.

use std::collections::BTreeSet;

use rustdrive_domain::{Access, AiProvider, ConsentState, Node, NodeId, Scope, TenantId};

use super::supports;
use crate::consistency;
use crate::context::RequestContext;
use crate::error::AppError;
use crate::uow::Tx;
use crate::usecases::Services;

/// The files among `nodes` that the caller may ask insights of: supported, not in the trash,
/// below no confidential folder, with write access, while the feature is on and the organization
/// consents.
///
/// Asked for every listing, so it costs the same for one node and for a page: nothing while the
/// feature is off, the token cannot write or no node is a candidate; else two queries and one
/// authorization check for all of them. A failure is logged and answers "none", because it must
/// not fail a listing, or an upload that is already stored.
pub async fn describable<'a>(
    s: &Services,
    ctx: &RequestContext,
    nodes: impl IntoIterator<Item = &'a Node>,
) -> BTreeSet<NodeId> {
    let Some(provider) = s.settings.ai.active_provider() else {
        return BTreeSet::new();
    };
    if ctx.require_scope(Scope::Write).is_err() {
        return BTreeSet::new();
    }
    let candidates: Vec<NodeId> = nodes
        .into_iter()
        .filter(|n| n.trash.is_none() && supports(&s.settings, n))
        .map(|n| n.id)
        .collect();
    if candidates.is_empty() {
        return BTreeSet::new();
    }
    let allowed = allowed(s, ctx, provider, candidates).await;
    allowed.unwrap_or_else(|err| {
        tracing::warn!(error = %err, "canDescribe could not be decided");
        BTreeSet::new()
    })
}

async fn allowed(
    s: &Services,
    ctx: &RequestContext,
    provider: &AiProvider,
    mut files: Vec<NodeId>,
) -> Result<BTreeSet<NodeId>, AppError> {
    let mut read = s.uow.begin_read(consistency::current()).await?;
    let tx = read.repos();
    if !is_consented(tx, ctx.tenant, provider).await? {
        return Ok(BTreeSet::new());
    }
    let confidential = tx.tree().below_confidential(ctx.tenant, &files).await?;
    // The authorization check takes a connection of its own.
    read.finish().await?;
    files.retain(|id| !confidential.contains(id));
    let access = s.authz.nodes_access(ctx, &files).await?;
    let writable = files.into_iter().zip(access);
    Ok(writable
        .filter(|(_, access)| access.is_some_and(|a| a.allows(Access::Write)))
        .map(|(id, _)| id)
        .collect())
}

/// Whether the consent is in force, without locking it: a listing must not make a withdrawal
/// wait.
async fn is_consented(
    tx: &mut dyn Tx,
    tenant: TenantId,
    provider: &AiProvider,
) -> Result<bool, AppError> {
    let consent = tx.ai_consent().find(tenant).await?;
    Ok(consent.is_some_and(|c| c.state(provider) == ConsentState::InForce))
}
