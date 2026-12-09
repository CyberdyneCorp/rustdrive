//! Audit checkpoint anchoring (owned by W2-ANCHOR; audit-anchoring spec, decisions C13 and
//! C14 of phase 6): `rustdrive:admin`, the tenant admin role and `drive.admin.audit`. A
//! change is audited (`audit.anchoring_updated`). Until W2-ANCHOR lands the handlers answer
//! 501 once the scope, permission and role pass.

use axum::extract::State;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::anchoring::{Anchoring, PutAnchoring};
use rustdrive_application::AppError;
use rustdrive_application::usecases::access;
use rustdrive_domain::Role;

use super::prelude::*;
use crate::auth::AdminAudit;
use crate::state::AppState;

/// The anchoring setting and the tenant's anchors, newest first.
#[utoipa::path(
    get,
    path = "/v1/admin/audit/anchoring",
    tag = "admin",
    operation_id = "getAuditAnchoring",
    params(PageQuery),
    responses(
        (status = 200, description = "The setting and one page of anchors", body = Anchoring),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn get_audit_anchoring(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin, AdminAudit>,
    ApiQuery(_query): ApiQuery<PageQuery>,
) -> ApiResult<Json<Anchoring>> {
    access::require_role_for(&app.services, &ctx, &[Role::Admin], "anchoring.get").await?;
    Err(AppError::not_implemented("anchoring.get").into())
}

/// Turn anchoring on or off and set its interval.
#[utoipa::path(
    put,
    path = "/v1/admin/audit/anchoring",
    tag = "admin",
    operation_id = "putAuditAnchoring",
    request_body = PutAnchoring,
    responses(
        (status = 200, description = "The stored setting", body = Anchoring),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn put_audit_anchoring(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin, AdminAudit>,
    ApiJson(_body): ApiJson<PutAnchoring>,
) -> ApiResult<Json<Anchoring>> {
    access::require_role_for(&app.services, &ctx, &[Role::Admin], "anchoring.put").await?;
    Err(AppError::not_implemented("anchoring.put").into())
}
