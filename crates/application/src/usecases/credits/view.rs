//! `GET /v1/admin/credits` (task 3.8; decision C12): the tenant's balance and one page of its
//! ledger, newest first, for tenant admins (`rustdrive:admin` and the admin role; 403 and an
//! `authz.denied` event otherwise).

use rustdrive_domain::{LedgerEntry, Role, Scope, Winston};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::usecases::{Services, access};

/// The balance and one page of the ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreditsView {
    pub balance: Winston,
    pub ledger: Page<LedgerEntry>,
}

/// The caller's tenant's credits.
pub async fn view(
    s: &Services,
    ctx: &RequestContext,
    page: &PageRequest,
) -> Result<CreditsView, AppError> {
    ctx.require_scope(Scope::Admin)?;
    access::require_role_for(s, ctx, &[Role::Admin], "credits.get").await?;
    let mut tx = s.uow.begin().await?;
    let balance = tx.credits().balance(ctx.tenant).await?;
    let ledger = tx.credits().ledger(ctx.tenant, page).await?;
    Ok(CreditsView { balance, ledger })
}
