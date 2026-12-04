//! Audit log: list, export and verify (owned by W2-AUDIT). Needs `drive.admin.audit`.

use axum::response::Response;
use rustdrive_api_types::admin::{AuditPage, AuditQuery, VerifyAuditReport, VerifyAuditRequest};

use super::prelude::*;

/// List the tenant's audit entries in sequence order.
#[utoipa::path(
    get,
    path = "/v1/admin/audit",
    tag = "admin",
    operation_id = "listAudit",
    params(AuditQuery),
    responses(
        (status = 200, description = "One page of entries", body = AuditPage),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn list_audit(
    _caller: RequireScope<Admin>,
    ApiQuery(_query): ApiQuery<AuditQuery>,
) -> ApiResult<Json<AuditPage>> {
    Err(ApiError::not_implemented("audit.list"))
}

/// Export the tenant's audit entries as JSON Lines, one entry per line.
#[utoipa::path(
    get,
    path = "/v1/admin/audit/export",
    tag = "admin",
    operation_id = "exportAudit",
    params(AuditQuery),
    responses(
        (status = 200, description = "Entries as JSON Lines", body = String, content_type = "application/jsonl"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn export_audit(
    _caller: RequireScope<Admin>,
    ApiQuery(_query): ApiQuery<AuditQuery>,
) -> ApiResult<Response> {
    Err(ApiError::not_implemented("audit.export"))
}

/// Re-compute the hash chain and check checkpoint signatures.
#[utoipa::path(
    post,
    path = "/v1/admin/audit/verify",
    tag = "admin",
    operation_id = "verifyAudit",
    request_body = VerifyAuditRequest,
    responses(
        (status = 200, description = "Verification result", body = VerifyAuditReport),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn verify_audit(
    _caller: RequireScope<Admin>,
    ApiJson(_request): ApiJson<VerifyAuditRequest>,
) -> ApiResult<Json<VerifyAuditReport>> {
    Err(ApiError::not_implemented("audit.verify"))
}
