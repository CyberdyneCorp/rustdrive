//! Hook bindings (owned by W2-HOOK-ADMIN; upload-hooks spec, decision C19 of phase 5): which
//! component version runs on which trigger, for which uploads, in which order. Every route
//! needs `rustdrive:admin` and `drive.admin.hooks`. Until W2-HOOK-ADMIN lands the handlers
//! answer 501.
#![allow(
    clippy::unused_async,
    reason = "contract stubs: the bodies land with their wave-2 streams"
)]

use rustdrive_api_types::PageQuery;
use rustdrive_api_types::hooks::{
    CreateHookBindingRequest, HookBinding, HookBindingList, UpdateHookBindingRequest,
};
use rustdrive_application::AppError;

use super::prelude::*;
use crate::auth::AdminHooks;

/// The tenant's bindings, by trigger, priority, then ID.
#[utoipa::path(
    get,
    path = "/v1/hook-bindings",
    tag = "hooks",
    operation_id = "listHookBindings",
    params(PageQuery),
    responses(
        (status = 200, description = "One page of bindings", body = HookBindingList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn list_hook_bindings(
    _caller: RequireScope<Admin, AdminHooks>,
    ApiQuery(_query): ApiQuery<PageQuery>,
) -> ApiResult<Json<HookBindingList>> {
    Err(AppError::not_implemented("hook_bindings.list").into())
}

/// Bind a component version to a trigger.
#[utoipa::path(
    post,
    path = "/v1/hook-bindings",
    tag = "hooks",
    operation_id = "createHookBinding",
    request_body = CreateHookBindingRequest,
    responses(
        (status = 201, description = "The binding", body = HookBinding),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn create_hook_binding(
    _caller: RequireScope<Admin, AdminHooks>,
    ApiJson(_body): ApiJson<CreateHookBindingRequest>,
) -> ApiResult<(StatusCode, Json<HookBinding>)> {
    Err(AppError::not_implemented("hook_bindings.create").into())
}

/// Enable, disable, refilter, reorder or rebind (another version of the same name).
#[utoipa::path(
    patch,
    path = "/v1/hook-bindings/{id}",
    tag = "hooks",
    operation_id = "updateHookBinding",
    params(("id" = Uuid, Path, description = "The binding's ID")),
    request_body = UpdateHookBindingRequest,
    responses(
        (status = 200, description = "The updated binding", body = HookBinding),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn update_hook_binding(
    _caller: RequireScope<Admin, AdminHooks>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiJson(_body): ApiJson<UpdateHookBindingRequest>,
) -> ApiResult<Json<HookBinding>> {
    Err(AppError::not_implemented("hook_bindings.update").into())
}

/// Remove a binding; the component version stays.
#[utoipa::path(
    delete,
    path = "/v1/hook-bindings/{id}",
    tag = "hooks",
    operation_id = "deleteHookBinding",
    params(("id" = Uuid, Path, description = "The binding's ID")),
    responses(
        (status = 204, description = "Deleted"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn delete_hook_binding(
    _caller: RequireScope<Admin, AdminHooks>,
    ApiPath(_id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    Err(AppError::not_implemented("hook_bindings.delete").into())
}
