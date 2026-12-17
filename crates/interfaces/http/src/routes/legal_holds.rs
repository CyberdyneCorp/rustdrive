//! Legal holds (retention R6 to R9, R20), for callers with `rustdrive:admin` and
//! `drive.admin.legal_hold`: the only routes that show a hold. The rules and the denials' audit
//! entries are in [`rustdrive_application::usecases::legal_holds`]; this file maps HTTP to it.

use rustdrive_api_types::PageQuery;
use rustdrive_api_types::legal_holds::{
    AddHoldTargetsRequest, HeldTarget, HeldTargetList, HoldChange, HoldFilter, HoldOn, HoldRelease,
    HoldTarget, HoldTargetKind, LegalHold, LegalHoldList, ListHoldsQuery, PlaceHoldRequest,
    ReleaseHoldRequest,
};
use rustdrive_application::ports::HoldSummary;
use rustdrive_application::usecases::legal_holds as uc;
use rustdrive_domain::{self as domain, DriveId, HoldId, NodeId, SubjectId};

use super::permissions::page_request;
use super::prelude::*;
use crate::conventions::{PageTokens, QueryBinding};

/// The organization's legal holds, newest first.
#[utoipa::path(
    get,
    path = "/v1/admin/legal-holds",
    tag = "retention",
    operation_id = "listLegalHolds",
    params(ListHoldsQuery),
    responses(
        (status = 200, description = "One page of holds", body = LegalHoldList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn list_legal_holds(
    RequireScope { ctx, services, .. }: RequireScope<Admin>,
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<ListHoldsQuery>,
) -> ApiResult<Json<LegalHoldList>> {
    let active_only = query.state.unwrap_or_default() == HoldFilter::Active;
    let binding = QueryBinding::new("legal_holds.list").param("active", &active_only.to_string());
    let now = services.clock.now();
    let page = PageQuery {
        page_size: query.page_size,
        page_token: query.page_token,
    };
    let page = page_request(&tokens, &ctx, &binding, page, now)?;
    let holds = uc::list_holds(&services, &ctx, active_only, &page).await?;
    Ok(Json(LegalHoldList {
        next_page_token: holds
            .next
            .map(|c| tokens.sign(ctx.tenant, &binding, &c, now))
            .transpose()?,
        holds: holds.items.into_iter().map(hold_dto).collect(),
    }))
}

/// Place a legal hold on files, folders, drives and users. They are covered when this answers.
#[utoipa::path(
    post,
    path = "/v1/admin/legal-holds",
    tag = "retention",
    operation_id = "placeLegalHold",
    request_body = PlaceHoldRequest,
    responses(
        (status = 201, description = "The hold, with what a delete had already taken from", body = HoldChange),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn place_legal_hold(
    RequireScope { ctx, services, .. }: RequireScope<Admin>,
    ApiJson(body): ApiJson<PlaceHoldRequest>,
) -> ApiResult<(StatusCode, Json<HoldChange>)> {
    let hold = uc::PlaceHold {
        name: body.name,
        reason: body.reason,
        targets: body.targets.into_iter().map(hold_on).collect(),
    };
    let change = uc::place_hold(&services, &ctx, hold).await?;
    Ok((StatusCode::CREATED, Json(change_dto(change))))
}

/// One legal hold, active or lifted.
#[utoipa::path(
    get,
    path = "/v1/admin/legal-holds/{holdId}",
    tag = "retention",
    operation_id = "getLegalHold",
    params(("holdId" = Uuid, Path)),
    responses(
        (status = 200, description = "The hold", body = LegalHold),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn get_legal_hold(
    RequireScope { ctx, services, .. }: RequireScope<Admin>,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<Json<LegalHold>> {
    let hold = uc::get_hold(&services, &ctx, HoldId::from_uuid(id)).await?;
    Ok(Json(hold_dto(hold)))
}

/// What a hold is on, oldest first, with what moves out of a held folder added.
#[utoipa::path(
    get,
    path = "/v1/admin/legal-holds/{holdId}/targets",
    tag = "retention",
    operation_id = "listLegalHoldTargets",
    params(("holdId" = Uuid, Path), PageQuery),
    responses(
        (status = 200, description = "One page of targets", body = HeldTargetList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn list_legal_hold_targets(
    RequireScope { ctx, services, .. }: RequireScope<Admin>,
    tokens: PageTokens,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<HeldTargetList>> {
    let binding = QueryBinding::new("legal_holds.targets").param("holdId", &id.to_string());
    let now = services.clock.now();
    let page = page_request(&tokens, &ctx, &binding, query, now)?;
    let targets = uc::list_targets(&services, &ctx, HoldId::from_uuid(id), &page).await?;
    Ok(Json(HeldTargetList {
        next_page_token: targets
            .next
            .map(|c| tokens.sign(ctx.tenant, &binding, &c, now))
            .transpose()?,
        targets: targets.items.into_iter().map(held_dto).collect(),
    }))
}

/// Put an active hold on more files, folders, drives and users. Those it is on already change
/// nothing; a lifted hold is 409 `conflict`.
#[utoipa::path(
    post,
    path = "/v1/admin/legal-holds/{holdId}/targets",
    tag = "retention",
    operation_id = "addLegalHoldTargets",
    params(("holdId" = Uuid, Path)),
    request_body = AddHoldTargetsRequest,
    responses(
        (status = 200, description = "The hold with its new targets", body = HoldChange),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn add_legal_hold_targets(
    RequireScope { ctx, services, .. }: RequireScope<Admin>,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(body): ApiJson<AddHoldTargetsRequest>,
) -> ApiResult<Json<HoldChange>> {
    let targets = body.targets.into_iter().map(hold_on).collect();
    let change = uc::add_targets(&services, &ctx, HoldId::from_uuid(id), targets).await?;
    Ok(Json(change_dto(change)))
}

/// Lift a hold for good, with a reason and its name typed. Content another hold covers stays
/// kept, and automatic deletion waits 7 more days.
#[utoipa::path(
    post,
    path = "/v1/admin/legal-holds/{holdId}/release",
    tag = "retention",
    operation_id = "releaseLegalHold",
    params(("holdId" = Uuid, Path)),
    request_body = ReleaseHoldRequest,
    responses(
        (status = 200, description = "The lifted hold", body = LegalHold),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn release_legal_hold(
    RequireScope { ctx, services, .. }: RequireScope<Admin>,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(body): ApiJson<ReleaseHoldRequest>,
) -> ApiResult<Json<LegalHold>> {
    let lift = uc::LiftHold {
        id: HoldId::from_uuid(id),
        reason: body.reason,
        confirm_name: body.confirm_name,
    };
    Ok(Json(hold_dto(uc::lift_hold(&services, &ctx, lift).await?)))
}

fn hold_on(on: HoldOn) -> uc::HoldOn {
    match on {
        HoldOn::NodeId(id) => uc::HoldOn::Node(NodeId::from_uuid(id)),
        HoldOn::DriveId(id) => uc::HoldOn::Drive(DriveId::from_uuid(id)),
        HoldOn::User(subject) => uc::HoldOn::User(SubjectId::new(subject)),
    }
}

fn hold_dto(summary: HoldSummary) -> LegalHold {
    let hold = summary.hold;
    LegalHold {
        id: hold.id.as_uuid(),
        name: hold.name,
        reason: hold.reason,
        placed_by: hold.placed_by.as_str().to_owned(),
        placed_at: hold.placed_at,
        release: hold.release.map(|release| HoldRelease {
            by: release.by.as_str().to_owned(),
            at: release.at,
            reason: release.reason,
        }),
        targets: summary.targets,
        derived_targets: summary.derived,
    }
}

fn change_dto(change: uc::HoldChange) -> HoldChange {
    HoldChange {
        hold: hold_dto(change.hold),
        added: change.added.iter().map(target_dto).collect(),
        partly_deleted: change.partly_deleted.iter().map(target_dto).collect(),
    }
}

fn held_dto(held: domain::HeldTarget) -> HeldTarget {
    HeldTarget {
        target: target_dto(&held.target),
        derived: held.derived,
        added_by: held.added_by.map(|by| by.as_str().to_owned()),
        added_at: held.added_at,
    }
}

fn target_dto(target: &domain::HoldTarget) -> HoldTarget {
    HoldTarget {
        kind: match target.kind() {
            domain::HoldTargetKind::File => HoldTargetKind::File,
            domain::HoldTargetKind::Folder => HoldTargetKind::Folder,
            domain::HoldTargetKind::Drive => HoldTargetKind::Drive,
            domain::HoldTargetKind::User => HoldTargetKind::User,
        },
        node_id: target.node().map(|node| node.as_uuid()),
        user: target.user().map(|user| user.as_str().to_owned()),
    }
}
