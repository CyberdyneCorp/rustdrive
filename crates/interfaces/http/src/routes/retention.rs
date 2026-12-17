//! Retention policies (retention R2, R3, R20), for callers with `rustdrive:admin` and
//! `drive.admin.retention`. The rules and the denials' audit entries are in
//! [`rustdrive_application::usecases::retention_policies`]; this file maps HTTP to it.

use rustdrive_api_types::retention::{
    DueContent, EffectiveNumber, EffectiveRetention, EffectiveTrashDays, Forever,
    PreviewRetentionRequest, PutRetentionPolicyRequest, RetentionPolicy, RetentionPolicyList,
    RetentionPreview, RetentionRevision, RetentionRules, TENANT_SCOPE, TrashDays,
};
use rustdrive_application::AppError;
use rustdrive_application::usecases::retention_policies::{self as uc, PolicyView, SetPolicy};
use rustdrive_domain::NodeId;
use rustdrive_domain::retention::{
    PolicyRevision, PolicyRules, PolicyScope, RuleSource, Sourced, TrashPeriod,
};

use super::prelude::*;
use crate::publishing::PublishingPorts;

/// The organization's retention policies: the tenant's own scope first, then every folder with
/// a policy in force or waiting.
#[utoipa::path(
    get,
    path = "/v1/admin/retention/policies",
    tag = "retention",
    operation_id = "listRetentionPolicies",
    responses(
        (status = 200, description = "Every scope with a policy, and the tenant's", body = RetentionPolicyList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn list_retention_policies(
    RequireScope { ctx, services, .. }: RequireScope<Admin>,
) -> ApiResult<Json<RetentionPolicyList>> {
    let policies = uc::list_policies(&services, &ctx).await?;
    Ok(Json(RetentionPolicyList {
        policies: policies.iter().map(policy_dto).collect(),
    }))
}

/// What applies in one scope and why, also where it has no policy of its own.
#[utoipa::path(
    get,
    path = "/v1/admin/retention/policies/{scope}",
    tag = "retention",
    operation_id = "getRetentionPolicy",
    params(("scope" = String, Path, description = "`tenant`, or a folder's ID")),
    responses(
        (status = 200, description = "The scope's policy and what applies there", body = RetentionPolicy),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn get_retention_policy(
    RequireScope { ctx, services, .. }: RequireScope<Admin>,
    ApiPath(scope): ApiPath<String>,
) -> ApiResult<Json<RetentionPolicy>> {
    let view = uc::get_policy(&services, &ctx, parse_scope(&scope)?).await?;
    Ok(Json(policy_dto(&view)))
}

/// What a change would do: how much would be due for deletion, when it would apply, and the
/// token that confirms it. Changes nothing.
#[utoipa::path(
    post,
    path = "/v1/admin/retention/policies/preview",
    tag = "retention",
    operation_id = "previewRetentionPolicy",
    request_body = PreviewRetentionRequest,
    responses(
        (status = 200, description = "The change's effect", body = RetentionPreview),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn preview_retention_policy(
    RequireScope { ctx, services, .. }: RequireScope<Admin>,
    PublishingPorts(publishing): PublishingPorts,
    ApiJson(body): ApiJson<PreviewRetentionRequest>,
) -> ApiResult<Json<RetentionPreview>> {
    let (scope, rules) = (parse_scope(&body.scope)?, rules_of(body.rules));
    let tokens = &publishing.confirmations;
    let preview = uc::preview_policy(&services, tokens, &ctx, scope, rules).await?;
    let (confirmation_token, expires_at) = preview.token.map(|t| (t.token, t.expires_at)).unzip();
    Ok(Json(RetentionPreview {
        current: policy_dto(&preview.current),
        shortens: preview.shortens,
        effective_at: preview.effective_at,
        due: DueContent {
            trashed_items: preview.due.trashed_items,
            trashed_bytes: preview.due.trashed_bytes,
            versions: preview.due.versions,
            version_bytes: preview.due.version_bytes,
        },
        confirmation_token,
        expires_at,
    }))
}

/// Replace a scope's rules.
///
/// A change that only keeps content longer applies at once. One that can delete something sooner
/// needs the token of its preview (409 `confirmation_invalid` without it) and applies after the
/// installation's delay (72 hours by default); until then it is `pending` and can be cancelled.
/// Rules that are all absent remove the policy.
#[utoipa::path(
    put,
    path = "/v1/admin/retention/policies/{scope}",
    tag = "retention",
    operation_id = "putRetentionPolicy",
    params(("scope" = String, Path, description = "`tenant`, or a folder's ID")),
    request_body = PutRetentionPolicyRequest,
    responses(
        (status = 200, description = "The scope's policy with the change, in force or pending", body = RetentionPolicy),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin", "rustdrive:write"])),
)]
pub(crate) async fn put_retention_policy(
    RequireScope { ctx, services, .. }: RequireScope<Admin>,
    ApiPath(scope): ApiPath<String>,
    ApiJson(body): ApiJson<PutRetentionPolicyRequest>,
) -> ApiResult<Json<RetentionPolicy>> {
    let change = SetPolicy {
        scope: parse_scope(&scope)?,
        rules: rules_of(body.rules),
        confirmation: body.confirmation_token.as_deref(),
    };
    let view = uc::set_policy(&services, &ctx, change).await?;
    Ok(Json(policy_dto(&view)))
}

/// Cancel the change of a scope that waits for its time; the rules in force stay. 404 when none
/// waits.
#[utoipa::path(
    delete,
    path = "/v1/admin/retention/policies/{scope}/pending",
    tag = "retention",
    operation_id = "cancelRetentionChange",
    params(("scope" = String, Path, description = "`tenant`, or a folder's ID")),
    responses(
        (status = 200, description = "The cancelled change", body = RetentionRevision),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin", "rustdrive:write"])),
)]
pub(crate) async fn cancel_retention_change(
    RequireScope { ctx, services, .. }: RequireScope<Admin>,
    ApiPath(scope): ApiPath<String>,
) -> ApiResult<Json<RetentionRevision>> {
    let cancelled = uc::cancel_policy(&services, &ctx, parse_scope(&scope)?).await?;
    Ok(Json(revision_dto(&cancelled)))
}

fn parse_scope(scope: &str) -> Result<PolicyScope, AppError> {
    if scope == TENANT_SCOPE {
        return Ok(PolicyScope::Tenant);
    }
    let folder = Uuid::parse_str(scope)
        .map_err(|_| AppError::invalid("a retention scope is `tenant` or a folder's ID"))?;
    Ok(PolicyScope::Folder(NodeId::from_uuid(folder)))
}

fn scope_name(scope: PolicyScope) -> String {
    scope
        .folder()
        .map_or_else(|| TENANT_SCOPE.to_owned(), |folder| folder.to_string())
}

fn rules_of(rules: RetentionRules) -> PolicyRules {
    PolicyRules {
        trash: rules.trash_days.map(|period| match period {
            TrashDays::Days(days) => TrashPeriod::Days(days),
            TrashDays::Forever(Forever::Forever) => TrashPeriod::Forever,
        }),
        version_keep_last: rules.version_keep_last,
        version_keep_days: rules.version_keep_days,
    }
}

fn rules_dto(rules: &PolicyRules) -> RetentionRules {
    RetentionRules {
        trash_days: rules.trash.map(trash_dto),
        version_keep_last: rules.version_keep_last,
        version_keep_days: rules.version_keep_days,
    }
}

fn trash_dto(period: TrashPeriod) -> TrashDays {
    match period {
        TrashPeriod::Days(days) => TrashDays::Days(days),
        TrashPeriod::Forever => TrashDays::Forever(Forever::Forever),
    }
}

fn source_name(source: RuleSource) -> String {
    match source {
        RuleSource::Policy(scope) => scope_name(scope),
        RuleSource::Installation => "installation".to_owned(),
    }
}

fn number_dto(rule: &Sourced<u32>) -> EffectiveNumber {
    EffectiveNumber {
        value: rule.value,
        source: source_name(rule.source),
    }
}

fn revision_dto(revision: &PolicyRevision) -> RetentionRevision {
    RetentionRevision {
        revision: revision.revision,
        rules: rules_dto(&revision.rules),
        effective_at: revision.effective_at,
        created_by: revision.created_by.as_str().to_owned(),
        created_at: revision.created_at,
    }
}

fn policy_dto(view: &PolicyView) -> RetentionPolicy {
    let effective = &view.effective;
    RetentionPolicy {
        scope: scope_name(view.policy.scope),
        in_force: view.policy.in_force.as_ref().map(revision_dto),
        pending: view.policy.pending.as_ref().map(revision_dto),
        effective: EffectiveRetention {
            trash_days: EffectiveTrashDays {
                value: trash_dto(effective.trash.value),
                source: source_name(effective.trash.source),
            },
            version_keep_last: effective.version_keep_last.as_ref().map(number_dto),
            version_keep_days: effective.version_keep_days.as_ref().map(number_dto),
        },
    }
}
