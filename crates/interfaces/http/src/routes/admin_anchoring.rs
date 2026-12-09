//! Audit checkpoint anchoring (W2-ANCHOR; audit-anchoring spec, decisions C13 and C14 of
//! phase 6): `rustdrive:admin`, `drive.admin.audit` and the tenant admin role. A change is
//! audited (`audit.anchoring_updated`). The use cases are
//! [`rustdrive_application::usecases::anchoring::settings`].

use axum::extract::State;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::anchoring::{AnchorState, Anchoring, AuditAnchor, PutAnchoring};
use rustdrive_application::usecases::anchoring::settings::{self, AnchoringView};
use rustdrive_domain as domain;

use super::files::page_request;
use super::prelude::*;
use crate::auth::AdminAudit;
use crate::conventions::{PageTokens, QueryBinding};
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
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<Anchoring>> {
    let binding = QueryBinding::new("admin.audit.anchoring");
    let (tenant, now) = (ctx.tenant, app.services.clock.now());
    let after = tokens.verify_opt(tenant, &binding, query.page_token.as_deref(), now)?;
    let page = page_request(after, query.page_size);
    let view = settings::get(&app.services, &ctx, &page).await?;
    let next = view.anchors.next.clone();
    Ok(Json(Anchoring {
        next_page_token: next
            .map(|c| tokens.sign(tenant, &binding, &c, now))
            .transpose()?,
        ..to_dto(view)
    }))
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
    ApiJson(body): ApiJson<PutAnchoring>,
) -> ApiResult<Json<Anchoring>> {
    let s = &app.services;
    settings::put(s, &ctx, body.enabled, body.interval_minutes).await?;
    let view = settings::get(s, &ctx, &page_request(None, None)).await?;
    Ok(Json(to_dto(view)))
}

/// The view without its page token (the caller signs it).
fn to_dto(view: AnchoringView) -> Anchoring {
    let settings = view.settings;
    Anchoring {
        enabled: settings.enabled,
        interval_minutes: settings.interval_minutes,
        updated_by: settings.updated_by.map(|s| s.as_str().to_owned()),
        updated_at: settings.updated_at,
        anchors: view.anchors.items.into_iter().map(anchor_dto).collect(),
        next_page_token: None,
    }
}

fn anchor_dto(anchor: domain::AuditAnchor) -> AuditAnchor {
    AuditAnchor {
        checkpoint_seq: anchor.checkpoint_seq,
        state: match anchor.state {
            domain::AnchorState::Pending => AnchorState::Pending,
            domain::AnchorState::Submitted => AnchorState::Submitted,
            domain::AnchorState::Confirmed => AnchorState::Confirmed,
            domain::AnchorState::Failed => AnchorState::Failed,
            domain::AnchorState::SkippedNoCredits => AnchorState::SkippedNoCredits,
        },
        item_id: anchor.item_id.map(|id| id.as_str().to_owned()),
        bundle_tx: anchor.bundle_tx.map(|id| id.as_str().to_owned()),
        cost: anchor.cost.to_string(),
        submitted_at: anchor.submitted_at,
        confirmed_at: anchor.confirmed_at,
    }
}
