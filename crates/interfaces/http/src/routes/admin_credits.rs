//! The tenant's Arweave credits (owned by W2-ARCHIVE; decision C12 of phase 6):
//! `rustdrive:admin` and the tenant admin role. Operators grant credits with
//! `rustdrive admin credits grant`; no route adds any. Until W2-ARCHIVE lands the handler
//! answers 501 once the scope and role pass.

use axum::extract::State;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::credits::Credits;
use rustdrive_application::AppError;
use rustdrive_application::usecases::access;
use rustdrive_domain::Role;

use super::prelude::*;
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
    ApiQuery(_query): ApiQuery<PageQuery>,
) -> ApiResult<Json<Credits>> {
    access::require_role_for(&app.services, &ctx, &[Role::Admin], "credits.get").await?;
    Err(AppError::not_implemented("credits.get").into())
}
