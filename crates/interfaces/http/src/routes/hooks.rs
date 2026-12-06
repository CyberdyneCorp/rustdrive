//! Hook components (owned by W2-HOOK-ADMIN; upload-hooks spec, decision C19 of phase 5):
//! upload, list, read, test against a sample and read runs. Every route needs `rustdrive:admin`
//! and `drive.admin.hooks`. Until W2-HOOK-ADMIN lands the handlers answer 501.
#![allow(
    clippy::unused_async,
    reason = "contract stubs: the bodies land with their wave-2 streams"
)]

use rustdrive_api_types::PageQuery;
use rustdrive_api_types::hooks::{
    HookComponent, HookComponentList, HookRunList, HookTestResult, TestHookQuery, UploadHookQuery,
};
use rustdrive_application::AppError;

use super::prelude::*;
use crate::auth::AdminHooks;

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
    _caller: RequireScope<Admin, AdminHooks>,
    ApiQuery(_query): ApiQuery<UploadHookQuery>,
) -> ApiResult<(StatusCode, Json<HookComponent>)> {
    Err(AppError::not_implemented("hooks.upload").into())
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
    _caller: RequireScope<Admin, AdminHooks>,
    ApiQuery(_query): ApiQuery<PageQuery>,
) -> ApiResult<Json<HookComponentList>> {
    Err(AppError::not_implemented("hooks.list").into())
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
    _caller: RequireScope<Admin, AdminHooks>,
    ApiPath(_id): ApiPath<Uuid>,
) -> ApiResult<Json<HookComponent>> {
    Err(AppError::not_implemented("hooks.get").into())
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
    _caller: RequireScope<Admin, AdminHooks>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiQuery(_query): ApiQuery<TestHookQuery>,
) -> ApiResult<Json<HookTestResult>> {
    Err(AppError::not_implemented("hooks.test").into())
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
    _caller: RequireScope<Admin, AdminHooks>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiQuery(_query): ApiQuery<PageQuery>,
) -> ApiResult<Json<HookRunList>> {
    Err(AppError::not_implemented("hooks.runs").into())
}
