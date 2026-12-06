//! A tenant's remote Pinning Service API (owned by W2-IPFS-PIN; ipfs-storage spec, decisions
//! C3 and C9 of phase 6): `rustdrive:admin` and the tenant admin role. The endpoint is checked
//! by the egress guard with the tenant allowlist (422 `egress_blocked`); the token is sealed
//! under the tenant key and never returned; a change is audited
//! (`tenant.remote_pinning_updated`). Until W2-IPFS-PIN lands the handlers answer 501 once the
//! scope and role pass.

use axum::extract::State;
use rustdrive_api_types::storage::{PutRemotePinning, RemotePinning};
use rustdrive_application::AppError;
use rustdrive_application::usecases::access;
use rustdrive_domain::Role;

use super::prelude::*;
use crate::state::AppState;

/// The tenant's remote pinning service, without its token.
#[utoipa::path(
    get,
    path = "/v1/admin/ipfs/remote-pinning",
    tag = "admin",
    operation_id = "getRemotePinning",
    responses(
        (status = 200, description = "The settings", body = RemotePinning),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn get_remote_pinning(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin>,
) -> ApiResult<Json<RemotePinning>> {
    access::require_role_for(&app.services, &ctx, &[Role::Admin], "remote_pinning.get").await?;
    Err(AppError::not_implemented("remote_pinning.get").into())
}

/// Configure the tenant's remote pinning service.
#[utoipa::path(
    put,
    path = "/v1/admin/ipfs/remote-pinning",
    tag = "admin",
    operation_id = "putRemotePinning",
    request_body = PutRemotePinning,
    responses(
        (status = 200, description = "The stored settings, without the token", body = RemotePinning),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn put_remote_pinning(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin>,
    ApiJson(_body): ApiJson<PutRemotePinning>,
) -> ApiResult<Json<RemotePinning>> {
    access::require_role_for(&app.services, &ctx, &[Role::Admin], "remote_pinning.put").await?;
    Err(AppError::not_implemented("remote_pinning.put").into())
}
