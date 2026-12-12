//! `GET /v1/me`: the caller as the request's authorization sees it (phase 4b C9). `rustdrive
//! whoami` prints it and the TUI hides admin actions with it.

use rustdrive_api_types::me::Me;
use rustdrive_application::RequestContext;

use super::prelude::*;

/// Describe the caller: subject, tenant, product roles, effective permissions, token scopes and
/// install permissions (`drive.operator.read` for an operator).
#[utoipa::path(
    get,
    path = "/v1/me",
    tag = "account",
    operation_id = "getMe",
    responses(
        (status = 200, description = "The caller", body = Me),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn get_me(RequireScope { ctx, .. }: RequireScope<Read>) -> ApiResult<Json<Me>> {
    Ok(Json(me_dto(&ctx)))
}

fn me_dto(ctx: &RequestContext) -> Me {
    Me {
        subject: ctx.subject.as_str().to_owned(),
        tenant_id: ctx.tenant.as_uuid(),
        roles: ctx.roles.iter().map(|r| r.name().to_owned()).collect(),
        permissions: ctx.permissions.iter().map(ToString::to_string).collect(),
        scopes: ctx.scopes.iter().map(|s| s.as_str().to_owned()).collect(),
        install_permissions: ctx
            .install_permissions
            .iter()
            .map(|p| p.as_str().to_owned())
            .collect(),
    }
}
