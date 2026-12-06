//! A subscription's delivery log, newest first (decision C11): one entry per attempt, and one
//! for each delivery whose first attempt is still queued. Reading it needs `rustdrive:read`
//! and the subscription's ownership (or a tenant admin acting with `rustdrive:admin`): anyone
//! else gets 404.

use rustdrive_domain::{Scope, WebhookId};

use super::manage::{Lock, visible};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::ports::webhook_delivery_repo::DeliveryLogEntry;
use crate::usecases::Services;

/// One page of subscription `id`'s delivery log.
pub async fn list_deliveries(
    s: &Services,
    ctx: &RequestContext,
    id: WebhookId,
    page: &PageRequest,
) -> Result<Page<DeliveryLogEntry>, AppError> {
    ctx.require_scope(Scope::Read)?;
    let mut tx = s.uow.begin().await?;
    visible(tx.as_mut(), ctx, id, Lock::No).await?;
    let log = tx.webhook_deliveries().log(ctx.tenant, id, page).await?;
    tx.rollback().await?;
    Ok(log)
}
