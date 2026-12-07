//! Audit log: list, export and verify (owned by W2-AUDIT; the anchor step of verify by phase 6's
//! W2-ANCHOR). Needs `drive.admin.audit`.

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use rustdrive_api_types::admin::{
    AuditEntry, AuditPage, AuditQuery, VerifyAuditReport, VerifyAuditRequest,
};
use rustdrive_api_types::anchoring::{AnchorCheck, AnchorCheckStatus};
use rustdrive_application::AppError;
use rustdrive_application::audit::admin::{self as audit, AuditExport};
use rustdrive_application::audit::anchors::{AnchorReport, AnchorStatus};
use rustdrive_application::audit::verify::VerifyReport;
use rustdrive_application::ports::audit_log::AuditEntry as Entry;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::usecases::anchoring::verify as anchoring;

use super::prelude::*;
use crate::conventions::{PageTokens, QueryBinding};
use crate::publishing::PublishingPorts;
use crate::state::AppState;

/// Entries per page when `pageSize` is not given.
const DEFAULT_PAGE_SIZE: u16 = 100;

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
    State(state): State<AppState>,
    caller: RequireScope<Admin, crate::auth::AdminAudit>,
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<AuditQuery>,
) -> ApiResult<Json<AuditPage>> {
    let size = query.page_size.unwrap_or(DEFAULT_PAGE_SIZE);
    let from = query.from.unwrap_or(1);
    let binding = QueryBinding::new("admin.audit.list").param("from", &from.to_string());
    let (tenant, now) = (caller.ctx.tenant, state.services.clock.now());
    let page = match tokens.verify_opt(tenant, &binding, query.page_token.as_deref(), now)? {
        Some(cursor) => PageRequest::after(cursor, size),
        None => PageRequest::first(size),
    };
    let page = audit::list(&state.services, &caller.ctx, from, &page).await?;
    Ok(Json(AuditPage {
        entries: page.items.iter().map(to_dto).collect(),
        next_page_token: page
            .next
            .map(|c| tokens.sign(tenant, &binding, &c, now))
            .transpose()?,
    }))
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
    State(state): State<AppState>,
    caller: RequireScope<Admin, crate::auth::AdminAudit>,
    ApiQuery(query): ApiQuery<AuditQuery>,
) -> ApiResult<Response> {
    let from = query.from.unwrap_or(1);
    let export = audit::export(&state.services, &caller.ctx, from).await?;
    let body = Body::from_stream(jsonl_pages(export));
    Ok(([(header::CONTENT_TYPE, "application/jsonl")], body).into_response())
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
    State(state): State<AppState>,
    caller: RequireScope<Admin, crate::auth::AdminAudit>,
    PublishingPorts(publishing): PublishingPorts,
    ApiJson(request): ApiJson<VerifyAuditRequest>,
) -> ApiResult<Json<VerifyAuditReport>> {
    let from = request.from.unwrap_or(1);
    let mut report = audit::verify(&state.services, &caller.ctx, from).await?;
    // Phase 6 (W2-ANCHOR): the checkpoint anchors on Arweave.
    report.anchors =
        anchoring::verify(&state.services, &publishing, &caller.ctx, request.anchors).await?;
    Ok(Json(report_dto(&report)))
}

/// One chunk per page of entries. A failure mid-way ends the body abruptly, so a truncated
/// export can never pass for a complete one.
fn jsonl_pages(
    export: AuditExport,
) -> impl futures::Stream<Item = Result<Bytes, AppError>> + Send + 'static {
    futures::stream::try_unfold(export, |mut export| async move {
        let Some(entries) = export.next_page().await? else {
            return Ok(None);
        };
        let mut chunk = Vec::new();
        for entry in &entries {
            serde_json::to_writer(&mut chunk, &to_dto(entry)).map_err(AppError::internal)?;
            chunk.push(b'\n');
        }
        Ok(Some((Bytes::from(chunk), export)))
    })
}

fn to_dto(entry: &Entry) -> AuditEntry {
    AuditEntry {
        seq: entry.seq,
        prev_hash: hex(&entry.prev_hash),
        entry_hash: hex(&entry.entry_hash),
        actor: entry.actor.as_ref().map(|a| a.as_str().to_owned()),
        action: entry.action.clone(),
        target: entry.target.clone(),
        payload: entry.payload.clone(),
        at: entry.at,
    }
}

/// `ok` is the chain's verdict, failed too by a failed anchor step; an `unchecked` one leaves
/// it to the chain.
fn report_dto(report: &VerifyReport) -> VerifyAuditReport {
    let anchors = report.anchors.as_ref().map(anchor_dto);
    let anchors_failed = anchors
        .as_ref()
        .is_some_and(|a| a.status == AnchorCheckStatus::Failed);
    VerifyAuditReport {
        ok: report.ok() && !anchors_failed,
        entries_checked: report.entries_checked,
        checkpoints_checked: report.checkpoints_checked,
        checked_through: report.checked_through,
        first_failed_seq: report.first_failed_seq,
        reason: report.reason.clone(),
        anchors,
    }
}

fn anchor_dto(report: &AnchorReport) -> AnchorCheck {
    AnchorCheck {
        status: match report.status() {
            AnchorStatus::Ok => AnchorCheckStatus::Ok,
            AnchorStatus::Failed => AnchorCheckStatus::Failed,
            AnchorStatus::Unchecked => AnchorCheckStatus::Unchecked,
        },
        checked: report.checked,
        mismatched: report.mismatched.clone(),
        missing: report.missing.clone(),
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}
