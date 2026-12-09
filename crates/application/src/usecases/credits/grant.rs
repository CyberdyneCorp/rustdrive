//! `rustdrive admin credits grant` (task 3.8; decision C12): an operator adds winston to a
//! tenant's balance. The ledger row and the audited, feed-hidden `credits.granted` event
//! (amount and new balance) are written in one transaction. There is no REST route for it.

use rustdrive_domain::{EventKind, NewEvent, OrgId, SubjectId, TenantId, Winston};

use crate::error::AppError;
use crate::ports::Clock;
use crate::uow::UnitOfWork;

/// What a grant did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Granted {
    pub tenant: TenantId,
    /// The balance after the grant.
    pub balance: Winston,
}

/// Adds `amount` (at least 1 winston) to the balance of `org`'s tenant as `actor`. An unknown
/// organization is `not_found`.
pub async fn grant(
    uow: &dyn UnitOfWork,
    clock: &dyn Clock,
    org: &OrgId,
    amount: Winston,
    actor: &SubjectId,
) -> Result<Granted, AppError> {
    if amount == Winston::ZERO {
        return Err(AppError::invalid("a grant adds at least 1 winston"));
    }
    let now = clock.now();
    let mut tx = uow.begin().await?;
    let tenant = tx
        .tenants()
        .find_by_org(org)
        .await?
        .ok_or_else(AppError::not_found)?
        .id;
    let balance = tx.credits().grant(tenant, amount, actor, now).await?;
    let event = NewEvent::new(tenant, EventKind::CreditsGranted, Some(actor.clone()))
        .field("amount", amount.to_string())
        .field("balance", balance.to_string());
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(Granted { tenant, balance })
}
