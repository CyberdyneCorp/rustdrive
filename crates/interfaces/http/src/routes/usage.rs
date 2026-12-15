//! Storage usage (quotas Q15, Q17): `GET /v1/usage` for every caller with `rustdrive:read`,
//! and the tenant admin's `/v1/admin/usage*` (`drive.admin.quotas` with `rustdrive:admin`;
//! setting a cap also needs `rustdrive:write`). The use cases are
//! [`rustdrive_application::usecases::usage`].

use rustdrive_api_types::usage::{
    AdminUsage, CallerUsage, ListUserUsageQuery, PlanStatus, PutCapRequest, SnapshotQuery,
    TenantUsage, Usage, UsageSnapshot, UsageSnapshotList, UserUsage, UserUsagePage, UserUsageSort,
};
use rustdrive_application::AppError;
use rustdrive_application::ports::usage_reports::UserUsage as UserFigures;
use rustdrive_application::ports::{DailyUsage, UserSort};
use rustdrive_application::usecases::usage::{
    self as uc, Figures, UsageView, format_day, parse_day,
};
use rustdrive_domain::{self as domain, SubjectId};

use super::files::page_request;
use super::prelude::*;
use crate::auth::AdminQuotas;
use crate::conventions::{PageTokens, QueryBinding};

/// The organization's storage figures and the caller's own.
#[utoipa::path(
    get,
    path = "/v1/usage",
    tag = "usage",
    operation_id = "getUsage",
    responses(
        (status = 200, description = "The organization's figures and the caller's", body = Usage),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn get_usage(
    RequireScope { ctx, services, .. }: RequireScope<Read>,
) -> ApiResult<Json<Usage>> {
    let view = uc::view(&services, &ctx).await?;
    Ok(Json(Usage {
        tenant: tenant_dto(&view),
        caller: caller_dto(&view.caller),
        enforced: view.enforced,
    }))
}

/// The usage view with the plan's state, the override and the last reconcile.
#[utoipa::path(
    get,
    path = "/v1/admin/usage",
    tag = "usage",
    operation_id = "getAdminUsage",
    responses(
        (status = 200, description = "The organization's figures and plan", body = AdminUsage),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn get_admin_usage(
    RequireScope { ctx, services, .. }: RequireScope<Admin, AdminQuotas>,
) -> ApiResult<Json<AdminUsage>> {
    let view = uc::admin_view(&services, &ctx).await?;
    Ok(Json(AdminUsage {
        tenant: tenant_dto(&view.usage),
        caller: caller_dto(&view.usage.caller),
        enforced: view.usage.enforced,
        plan_status: plan_status_dto(view.plan_status),
        entitlement_expires_at: view.entitlement_expires_at,
        synced_at: view.synced_at,
        sync_error: view.sync_error,
        override_bytes: view.override_bytes,
        override_reason: view.override_reason,
        reconciled_at: view.usage.reconciled_at,
    }))
}

/// The organization's users with their usage and caps, one page at a time.
#[utoipa::path(
    get,
    path = "/v1/admin/usage/users",
    tag = "usage",
    operation_id = "listUserUsage",
    params(ListUserUsageQuery),
    responses(
        (status = 200, description = "One page of users", body = UserUsagePage),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn list_user_usage(
    RequireScope { ctx, services, .. }: RequireScope<Admin, AdminQuotas>,
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<ListUserUsageQuery>,
) -> ApiResult<Json<UserUsagePage>> {
    let sort = query.sort.unwrap_or_default();
    let binding = QueryBinding::new("admin.usage.users").param("sort", sort_name(sort));
    let (tenant, now) = (ctx.tenant, services.clock.now());
    let after = tokens.verify_opt(tenant, &binding, query.page_token.as_deref(), now)?;
    let page = page_request(after, query.page_size);
    let sort = match sort {
        UserUsageSort::Used => UserSort::Used,
        UserUsageSort::Cap => UserSort::Cap,
    };
    let users = uc::list_users(&services, &ctx, sort, &page).await?;
    Ok(Json(UserUsagePage {
        users: users.items.iter().map(user_dto).collect(),
        next_page_token: users
            .next
            .map(|c| tokens.sign(tenant, &binding, &c, now))
            .transpose()?,
    }))
}

/// Set a user's storage cap. It applies in addition to the organization's limit and may be
/// below the user's current usage; their further writes are then refused.
#[utoipa::path(
    put,
    path = "/v1/admin/usage/users/{subject}/cap",
    tag = "usage",
    operation_id = "putUserCap",
    params(("subject" = String, Path)),
    request_body = PutCapRequest,
    responses(
        (status = 200, description = "The user with the new cap", body = UserUsage),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin", "rustdrive:write"])),
)]
pub(crate) async fn put_user_cap(
    RequireScope { ctx, services, .. }: RequireScope<Admin, AdminQuotas>,
    ApiPath(subject): ApiPath<String>,
    ApiJson(body): ApiJson<PutCapRequest>,
) -> ApiResult<Json<UserUsage>> {
    let subject = SubjectId::new(subject);
    let user = uc::set_cap(&services, &ctx, &subject, Some(body.cap_bytes)).await?;
    Ok(Json(user_dto(&user)))
}

/// Remove a user's storage cap.
#[utoipa::path(
    delete,
    path = "/v1/admin/usage/users/{subject}/cap",
    tag = "usage",
    operation_id = "deleteUserCap",
    params(("subject" = String, Path)),
    responses(
        (status = 204, description = "Removed"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin", "rustdrive:write"])),
)]
pub(crate) async fn delete_user_cap(
    RequireScope { ctx, services, .. }: RequireScope<Admin, AdminQuotas>,
    ApiPath(subject): ApiPath<String>,
) -> ApiResult<StatusCode> {
    uc::set_cap(&services, &ctx, &SubjectId::new(subject), None).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Sync the organization's plan from its entitlements now. Asynchronous; repeated requests
/// within a minute are accepted and change nothing.
#[utoipa::path(
    post,
    path = "/v1/admin/usage/refresh-plan",
    tag = "usage",
    operation_id = "refreshPlan",
    responses(
        (status = 202, description = "The plan sync is queued"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn refresh_plan(
    RequireScope { ctx, services, .. }: RequireScope<Admin, AdminQuotas>,
) -> ApiResult<StatusCode> {
    uc::refresh_plan(&services, &ctx).await?;
    Ok(StatusCode::ACCEPTED)
}

/// The organization's daily usage snapshots, oldest first.
#[utoipa::path(
    get,
    path = "/v1/admin/usage/snapshots",
    tag = "usage",
    operation_id = "listUsageSnapshots",
    params(SnapshotQuery),
    responses(
        (status = 200, description = "One row per day with a snapshot", body = UsageSnapshotList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn list_usage_snapshots(
    RequireScope { ctx, services, .. }: RequireScope<Admin, AdminQuotas>,
    ApiQuery(query): ApiQuery<SnapshotQuery>,
) -> ApiResult<Json<UsageSnapshotList>> {
    let from = query.from.as_deref().map(parse_day).transpose()?;
    let to = query.to.as_deref().map(parse_day).transpose()?;
    let rows = uc::snapshots(&services, &ctx, from, to).await?;
    let snapshots = rows.iter().map(snapshot_dto).collect::<Result<_, _>>()?;
    Ok(Json(UsageSnapshotList { snapshots }))
}

fn sort_name(sort: UserUsageSort) -> &'static str {
    match sort {
        UserUsageSort::Used => "used",
        UserUsageSort::Cap => "cap",
    }
}

fn tenant_dto(view: &UsageView) -> TenantUsage {
    TenantUsage {
        used_bytes: view.tenant.used,
        pending_bytes: view.tenant.pending,
        limit_bytes: view.tenant.limit,
        level: view.tenant.level.percent(),
        plan: view.plan.as_ref().map(|p| p.as_str().to_owned()),
    }
}

fn caller_dto(caller: &Figures) -> CallerUsage {
    CallerUsage {
        used_bytes: caller.used,
        pending_bytes: caller.pending,
        cap_bytes: caller.limit,
        level: caller.level.percent(),
    }
}

fn user_dto(user: &UserFigures) -> UserUsage {
    UserUsage {
        subject: user.subject.as_str().to_owned(),
        used_bytes: user.logical,
        pending_bytes: user.reserved,
        cap_bytes: user.cap,
        level: user.level.percent(),
    }
}

/// A tenant admin's row: no physical bytes (they are the operator's cost, Q17).
fn snapshot_dto(row: &DailyUsage) -> Result<UsageSnapshot, AppError> {
    Ok(UsageSnapshot {
        day: format_day(row.day)?,
        used_bytes: row.logical,
        peak_bytes: row.peak,
        pending_bytes: row.reserved,
        versions: row.versions,
        plan: row.plan.as_ref().map(|p| p.as_str().to_owned()),
        limit_bytes: row.limit,
        taken_at: row.taken_at,
    })
}

pub(crate) fn plan_status_dto(status: domain::PlanStatus) -> PlanStatus {
    match status {
        domain::PlanStatus::Entitled => PlanStatus::Entitled,
        domain::PlanStatus::Operator => PlanStatus::Operator,
        domain::PlanStatus::Fallback => PlanStatus::Fallback,
        domain::PlanStatus::UnknownPlan => PlanStatus::UnknownPlan,
        domain::PlanStatus::Unauthorized => PlanStatus::Unauthorized,
    }
}
