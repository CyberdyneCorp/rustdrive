//! The tenant egress allowlist (owned by W2-EGRESS; webhooks spec, decision C6 of phase 5),
//! for callers with `rustdrive:admin` and the tenant admin role. A replacement is audited as
//! `tenant.egress_updated`; an invalid entry is 400 and changes nothing.
use rustdrive_api_types::egress::EgressAllowlist;
use rustdrive_application::usecases::egress::allowlist;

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
    RequireScope { ctx, services, .. }: RequireScope<Admin>,
) -> ApiResult<Json<EgressAllowlist>> {
    let stored = allowlist::get_allowlist(&services, &ctx).await?;
    Ok(Json(EgressAllowlist {
        hosts: allowlist::host_strings(&stored),
    }))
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
    RequireScope { ctx, services, .. }: RequireScope<Admin>,
    ApiJson(body): ApiJson<EgressAllowlist>,
) -> ApiResult<Json<EgressAllowlist>> {
    let stored = allowlist::set_allowlist(&services, &ctx, body.hosts.as_deref()).await?;
    Ok(Json(EgressAllowlist {
        hosts: allowlist::host_strings(&stored),
    }))
}
