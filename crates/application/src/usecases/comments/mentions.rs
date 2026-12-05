//! The mention check (decision C7): every mentioned user is a member of the tenant and can
//! read the file. A mention never implies sharing.

use rustdrive_domain::{CommentBody, NodeId, SubjectId};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::usecases::Services;

/// The users `body` mentions, sorted, each a tenant member who can read `node`; otherwise 422
/// `invalid_mention` naming the others in the body's order. Call it before beginning the
/// transaction that writes the comment: it reads the member directory in a transaction of its
/// own and asks [`crate::ports::AuthzPort::readers_among`] (one concurrent check per member).
/// An undetermined graph answer is 503, never a refusal.
pub(super) async fn checked_mentions(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    body: &CommentBody,
) -> Result<Vec<SubjectId>, AppError> {
    let mentioned = body.mentions()?;
    if mentioned.is_empty() {
        return Ok(mentioned);
    }
    let members = members_among(s, ctx, &mentioned).await?;
    let readers = s.authz.readers_among(ctx, node, &members).await?;
    let allowed: Vec<&SubjectId> = members
        .iter()
        .zip(readers)
        .filter_map(|(user, reads)| reads.then_some(user))
        .collect();
    let refused: Vec<SubjectId> = mentioned
        .iter()
        .filter(|user| !allowed.contains(user))
        .cloned()
        .collect();
    if !refused.is_empty() {
        return Err(AppError::invalid_mention(refused));
    }
    let mut mentions = mentioned;
    mentions.sort();
    Ok(mentions)
}

/// Those of `users` who signed in to the caller's tenant, in input order.
async fn members_among(
    s: &Services,
    ctx: &RequestContext,
    users: &[SubjectId],
) -> Result<Vec<SubjectId>, AppError> {
    let mut tx = s.uow.begin().await?;
    let mut members = Vec::with_capacity(users.len());
    for user in users {
        if tx.members().find(ctx.tenant, user).await?.is_some() {
            members.push(user.clone());
        }
    }
    tx.rollback().await?;
    Ok(members)
}
