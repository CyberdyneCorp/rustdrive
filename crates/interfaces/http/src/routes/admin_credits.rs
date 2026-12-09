//! The tenant's Arweave credits (W2-ARCHIVE; decision C12 of phase 6): `rustdrive:admin` and
//! the tenant admin role. Operators grant credits with `rustdrive admin credits grant`; no
//! route adds any. The use case is [`rustdrive_application::usecases::credits::view`].

use axum::extract::State;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::credits::{CreditRefKind, Credits, LedgerEntry, LedgerKind};
use rustdrive_application::usecases::credits;
use rustdrive_domain as domain;

use super::files::page_request;
use super::prelude::*;
use crate::conventions::{PageTokens, QueryBinding};
use crate::state::AppState;

/// The balance and the ledger, newest first.
#[utoipa::path(
    get,
    path = "/v1/admin/credits",
    tag = "admin",
    operation_id = "getCredits",
    params(PageQuery),
    responses(
        (status = 200, description = "The balance and one page of the ledger", body = Credits),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn get_credits(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin>,
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<Credits>> {
    let binding = QueryBinding::new("admin.credits.get");
    let (tenant, now) = (ctx.tenant, app.services.clock.now());
    let after = tokens.verify_opt(tenant, &binding, query.page_token.as_deref(), now)?;
    let page = page_request(after, query.page_size);
    let view = credits::view(&app.services, &ctx, &page).await?;
    Ok(Json(Credits {
        balance: view.balance.to_string(),
        ledger: view.ledger.items.into_iter().map(entry_dto).collect(),
        next_page_token: view
            .ledger
            .next
            .map(|c| tokens.sign(tenant, &binding, &c, now))
            .transpose()?,
    }))
}

fn entry_dto(entry: domain::LedgerEntry) -> LedgerEntry {
    LedgerEntry {
        kind: match entry.kind {
            domain::LedgerKind::Grant => LedgerKind::Grant,
            domain::LedgerKind::Reserve => LedgerKind::Reserve,
            domain::LedgerKind::Settle => LedgerKind::Settle,
            domain::LedgerKind::Refund => LedgerKind::Refund,
        },
        amount: entry.amount.to_string(),
        ref_kind: entry.reference.map(|r| match r.kind {
            domain::CreditRefKind::Archive => CreditRefKind::ArweaveArchive,
            domain::CreditRefKind::Anchor => CreditRefKind::AuditAnchor,
            domain::CreditRefKind::Site => CreditRefKind::SiteSnapshot,
        }),
        ref_id: entry.reference.map(|r| r.id),
        actor: entry.actor.map(|a| a.as_str().to_owned()),
        at: entry.at,
    }
}
