//! The tenant egress allowlist (owned by W2-EGRESS; webhooks spec, decision C6 of phase 5),
//! for callers with `rustdrive:admin` and the tenant admin role. Until W2-EGRESS lands the
//! handlers answer 501.
use axum::extract::State;
use rustdrive_api_types::egress::EgressAllowlist;
use rustdrive_application::AppError;
use rustdrive_application::usecases::egress::allowlist;

use crate::state::AppState;

use super::prelude::*;

/// The hosts webhooks and hook `http-fetch` calls may reach.
#[utoipa::path(
    get,
    path = "/v1/admin/egress-allowlist",
    tag = "admin",
    operation_id = "getEgressAllowlist",
    responses(
        (status = 200, description = "The allowlist", body = EgressAllowlist),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn get_egress_allowlist(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin>,
) -> ApiResult<Json<EgressAllowlist>> {
    allowlist::authorize(&app.services, &ctx, "egress.get").await?;
    Err(AppError::not_implemented("egress.get").into())
}

/// Replace the allowlist (`hosts: null` allows every public host, `[]` none).
#[utoipa::path(
    put,
    path = "/v1/admin/egress-allowlist",
    tag = "admin",
    operation_id = "putEgressAllowlist",
    request_body = EgressAllowlist,
    responses(
        (status = 200, description = "The stored allowlist", body = EgressAllowlist),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn put_egress_allowlist(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin>,
    ApiJson(_body): ApiJson<EgressAllowlist>,
) -> ApiResult<Json<EgressAllowlist>> {
    allowlist::authorize(&app.services, &ctx, "egress.put").await?;
    Err(AppError::not_implemented("egress.put").into())
}
