//! A tenant's remote Pinning Service API (owned by W2-IPFS-PIN; ipfs-storage spec, decisions
//! C3 and C9 of phase 6): `rustdrive:admin` and the tenant admin role. The endpoint is checked
//! by the egress guard with the tenant allowlist (422 `egress_blocked`, 503 when the guard
//! cannot decide); the token is sealed under the tenant key and never returned; a change is
//! audited (`tenant.remote_pinning_updated`).

use axum::extract::State;
use rustdrive_api_types::storage::{PutRemotePinning, RemotePinning};
use rustdrive_application::usecases::ipfs::remote::{self, PutSettings};
use rustdrive_domain as domain;

use super::prelude::*;
use crate::egress::Egress;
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
    let settings = remote::get_settings(&app.services, &ctx).await?;
    Ok(Json(settings.map_or_else(unconfigured, view)))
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
    Egress(egress): Egress,
    ApiJson(body): ApiJson<PutRemotePinning>,
) -> ApiResult<Json<RemotePinning>> {
    let cmd = PutSettings {
        endpoint: body.endpoint,
        token: body.token,
        enabled: body.enabled,
    };
    let stored = remote::put_settings(&app.services, egress.as_ref(), &ctx, cmd).await?;
    Ok(Json(view(stored)))
}

fn unconfigured() -> RemotePinning {
    RemotePinning {
        endpoint: None,
        enabled: false,
        token_set: false,
        updated_by: None,
        updated_at: None,
    }
}

fn view(settings: domain::RemotePinning) -> RemotePinning {
    RemotePinning {
        endpoint: Some(settings.endpoint),
        enabled: settings.enabled,
        token_set: !settings.sealed_token.is_empty(),
        updated_by: Some(settings.updated_by.as_str().to_owned()),
        updated_at: Some(settings.updated_at),
    }
}
