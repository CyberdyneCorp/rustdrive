//! Hook components (owned by W2-HOOK-ADMIN; upload-hooks spec, decision C19 of phase 5):
//! upload, list, read, test against a sample and read runs. Every route needs `rustdrive:admin`
//! and `drive.admin.hooks`. A component is validated by the hooks role before it is stored (422
//! `invalid_component`, or 503 without a hooks role); a test writes only its run rows.

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::header::CONTENT_LENGTH;
use futures::TryStreamExt;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::hooks::{
    HookAnnotation, HookComponent, HookComponentList, HookComponentState, HookLogLine, HookOutcome,
    HookRun, HookRunList, HookRunResult, HookTestResult, HookTrigger, TestHookQuery,
    UploadHookQuery,
};
use rustdrive_application::ports::RunReport;
use rustdrive_application::usecases::hooks::components::{self as uc, ComponentView};
use rustdrive_application::usecases::hooks::runs::list_runs;
use rustdrive_application::usecases::hooks::test_run::{TestResult, TestSample, test_component};
use rustdrive_application::{AppError, ErrorCode};
use rustdrive_domain::{self as domain, HookComponentId, RunOutcome};

use super::files_upload::mime_type;
use super::permissions::page_request;
use super::prelude::*;
use crate::auth::AdminHooks;
use crate::conventions::{PageTokens, QueryBinding};
use crate::state::AppState;

/// Upload the next version of a component; the hooks role validates it first.
#[utoipa::path(
    post,
    path = "/v1/hooks",
    tag = "hooks",
    operation_id = "uploadHookComponent",
    params(UploadHookQuery),
    request_body(content = Binary, content_type = "application/wasm"),
    responses(
        (status = 201, description = "The stored, staged component version", body = HookComponent),
        (status = 422, description = "Not a component of a supported world (`invalid_component`)", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "No hooks role is configured or reachable", body = Problem, content_type = "application/problem+json"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn upload_hook_component(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin, AdminHooks>,
    ApiQuery(query): ApiQuery<UploadHookQuery>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<(StatusCode, Json<HookComponent>)> {
    let max = app.services.settings.hooks.max_component_bytes;
    let wasm = read_capped(&headers, body, max, "a hook component").await?;
    let stored = uc::upload_component(&app.services, &ctx, &query.name, wasm).await?;
    Ok((StatusCode::CREATED, Json(component_dto(stored))))
}

/// The tenant's component versions, by name then version.
#[utoipa::path(
    get,
    path = "/v1/hooks",
    tag = "hooks",
    operation_id = "listHookComponents",
    params(PageQuery),
    responses(
        (status = 200, description = "One page of components", body = HookComponentList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn list_hook_components(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin, AdminHooks>,
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<HookComponentList>> {
    let binding = QueryBinding::new("hooks.list");
    let now = app.services.clock.now();
    let page = page_request(&tokens, &ctx, &binding, query, now)?;
    let components = uc::list_components(&app.services, &ctx, &page).await?;
    Ok(Json(HookComponentList {
        next_page_token: components
            .next
            .map(|c| tokens.sign(ctx.tenant, &binding, &c, now))
            .transpose()?,
        components: components.items.into_iter().map(component_dto).collect(),
    }))
}

/// One component version.
#[utoipa::path(
    get,
    path = "/v1/hooks/{id}",
    tag = "hooks",
    operation_id = "getHookComponent",
    params(("id" = Uuid, Path, description = "The component version's ID")),
    responses(
        (status = 200, description = "The component version", body = HookComponent),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn get_hook_component(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin, AdminHooks>,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<Json<HookComponent>> {
    let id = HookComponentId::from_uuid(id);
    let component = uc::get_component(&app.services, &ctx, id).await?;
    Ok(Json(component_dto(component)))
}

/// Run the component on a sample file; nothing is committed.
#[utoipa::path(
    post,
    path = "/v1/hooks/{id}/test",
    tag = "hooks",
    operation_id = "testHookComponent",
    params(("id" = Uuid, Path, description = "The component version's ID"), TestHookQuery),
    request_body(content = Binary, content_type = "application/octet-stream"),
    responses(
        (status = 200, description = "What the runs decided and would write", body = HookTestResult),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn test_hook_component(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin, AdminHooks>,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<TestHookQuery>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Json<HookTestResult>> {
    let max = app.services.settings.simple_upload_max_bytes;
    let data = read_capped(&headers, body, max, "a test sample").await?;
    let sample = TestSample {
        name: query.name,
        mime_type: query.mime_type.unwrap_or_else(|| mime_type(None)),
        data,
    };
    let id = HookComponentId::from_uuid(id);
    let result = test_component(&app.services, &ctx, id, sample).await?;
    Ok(Json(test_dto(result)))
}

/// The component version's runs, newest first.
#[utoipa::path(
    get,
    path = "/v1/hooks/{id}/runs",
    tag = "hooks",
    operation_id = "listHookRuns",
    params(("id" = Uuid, Path, description = "The component version's ID"), PageQuery),
    responses(
        (status = 200, description = "One page of runs", body = HookRunList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn list_hook_runs(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin, AdminHooks>,
    tokens: PageTokens,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<HookRunList>> {
    let binding = QueryBinding::new("hooks.runs").param("id", &id.to_string());
    let now = app.services.clock.now();
    let page = page_request(&tokens, &ctx, &binding, query, now)?;
    let id = HookComponentId::from_uuid(id);
    let runs = list_runs(&app.services, &ctx, id, &page).await?;
    Ok(Json(HookRunList {
        next_page_token: runs
            .next
            .map(|c| tokens.sign(ctx.tenant, &binding, &c, now))
            .transpose()?,
        runs: runs.items.into_iter().map(run_dto).collect(),
    }))
}

/// The request body, refused with 413 past `max` bytes (by `Content-Length` before reading,
/// else while reading).
async fn read_capped(
    headers: &HeaderMap,
    body: Body,
    max: u64,
    what: &str,
) -> Result<Bytes, AppError> {
    let too_large = || {
        AppError::new(
            ErrorCode::PayloadTooLarge,
            format!("{what} is at most {max} bytes"),
        )
    };
    let declared = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|len| len > max) {
        return Err(too_large());
    }
    let mut data = Vec::new();
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream
        .try_next()
        .await
        .map_err(|e| AppError::invalid(format!("reading the request body: {e}")))?
    {
        if (data.len() + chunk.len()) as u64 > max {
            return Err(too_large());
        }
        data.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(data))
}

fn component_dto(view: ComponentView) -> HookComponent {
    let ComponentView {
        component: c,
        bound,
    } = view;
    HookComponent {
        id: c.id.as_uuid(),
        name: c.name.as_str().to_owned(),
        version: c.version,
        sha256: c.sha256,
        wit_version: c.wit_version,
        size: c.size,
        state: if bound {
            HookComponentState::Bound
        } else {
            HookComponentState::Staged
        },
        created_by: c.created_by.as_str().to_owned(),
        created_at: c.created_at,
    }
}

fn outcome_dto(outcome: RunOutcome) -> HookOutcome {
    match outcome {
        RunOutcome::Accepted => HookOutcome::Accepted,
        RunOutcome::Rejected => HookOutcome::Rejected,
        RunOutcome::Completed => HookOutcome::Completed,
        RunOutcome::Failed => HookOutcome::Failed,
        RunOutcome::Trapped => HookOutcome::Trapped,
        RunOutcome::Timeout => HookOutcome::Timeout,
        RunOutcome::LimitExceeded => HookOutcome::LimitExceeded,
        RunOutcome::Crashed => HookOutcome::Crashed,
    }
}

fn trigger_dto(trigger: domain::HookTrigger) -> HookTrigger {
    match trigger {
        domain::HookTrigger::PreCommit => HookTrigger::PreCommit,
        domain::HookTrigger::PostCommit => HookTrigger::PostCommit,
        domain::HookTrigger::Test => HookTrigger::Test,
    }
}

fn report_dto(report: RunReport) -> HookRunResult {
    HookRunResult {
        outcome: outcome_dto(report.outcome),
        reason: report.reason,
        metadata: report.metadata,
        labels: report.labels,
        annotations: report
            .annotations
            .into_iter()
            .map(|a| HookAnnotation {
                anchor: a.anchor,
                body: a.body,
            })
            .collect(),
        logs: report
            .logs
            .into_iter()
            .map(|l| HookLogLine {
                level: l.level,
                message: l.message,
            })
            .collect(),
        fuel: report.fuel,
        duration_ms: u64::try_from(report.duration.as_millis()).unwrap_or(u64::MAX),
        error: report.error,
    }
}

fn test_dto(result: TestResult) -> HookTestResult {
    HookTestResult {
        pre_commit: report_dto(result.pre_commit),
        post_commit: result.post_commit.map(report_dto),
    }
}

fn run_dto(run: domain::HookRunRecord) -> HookRun {
    HookRun {
        id: run.id.as_uuid(),
        binding_id: run.binding.map(|b| b.as_uuid()),
        trigger: trigger_dto(run.trigger),
        file_id: run.node.map(|n| n.as_uuid()),
        version_id: run.version.map(|v| v.as_uuid()),
        outcome: outcome_dto(run.outcome),
        reason: run.reason,
        fuel: run.fuel,
        duration_ms: run.duration_ms,
        error: run.error,
        at: run.at,
    }
}
