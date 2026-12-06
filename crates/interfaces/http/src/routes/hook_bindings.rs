//! Hook bindings (owned by W2-HOOK-ADMIN; upload-hooks spec, decision C19 of phase 5): which
//! component version runs on which trigger, for which uploads, in which order. Every route
//! needs `rustdrive:admin` and `drive.admin.hooks`. A filter folder the admin cannot read is
//! 404; rebinding to another component name is 422 `invalid_component`.

use axum::extract::State;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::hooks::{
    CreateHookBindingRequest, HookBinding, HookBindingFilter, HookBindingList, HookBindingTrigger,
    UpdateHookBindingRequest,
};
use rustdrive_application::usecases::hooks::bindings::{self as uc, BindingChanges, NewBinding};
use rustdrive_domain::{self as domain, HookBindingId, HookComponentId, HookFilter, NodeId};

use super::permissions::page_request;
use super::prelude::*;
use crate::auth::AdminHooks;
use crate::conventions::{PageTokens, QueryBinding};
use crate::state::AppState;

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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin, AdminHooks>,
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<HookBindingList>> {
    let binding = QueryBinding::new("hook_bindings.list");
    let now = app.services.clock.now();
    let page = page_request(&tokens, &ctx, &binding, query, now)?;
    let bindings = uc::list_bindings(&app.services, &ctx, &page).await?;
    Ok(Json(HookBindingList {
        next_page_token: bindings
            .next
            .map(|c| tokens.sign(ctx.tenant, &binding, &c, now))
            .transpose()?,
        bindings: bindings.items.into_iter().map(binding_dto).collect(),
    }))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin, AdminHooks>,
    ApiJson(body): ApiJson<CreateHookBindingRequest>,
) -> ApiResult<(StatusCode, Json<HookBinding>)> {
    let new = NewBinding {
        component: HookComponentId::from_uuid(body.component_id),
        trigger: trigger_of(body.trigger),
        filter: filter_of(body.filter),
        priority: body.priority,
        enabled: body.enabled,
        fail_open: body.fail_open,
    };
    let binding = uc::create_binding(&app.services, &ctx, new).await?;
    Ok((StatusCode::CREATED, Json(binding_dto(binding))))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin, AdminHooks>,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(body): ApiJson<UpdateHookBindingRequest>,
) -> ApiResult<Json<HookBinding>> {
    let changes = BindingChanges {
        component: body.component_id.map(HookComponentId::from_uuid),
        filter: body.filter.map(filter_of),
        priority: body.priority,
        enabled: body.enabled,
        fail_open: body.fail_open,
    };
    let id = HookBindingId::from_uuid(id);
    let binding = uc::update_binding(&app.services, &ctx, id, changes).await?;
    Ok(Json(binding_dto(binding)))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin, AdminHooks>,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    uc::delete_binding(&app.services, &ctx, HookBindingId::from_uuid(id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn trigger_of(trigger: HookBindingTrigger) -> domain::HookTrigger {
    match trigger {
        HookBindingTrigger::PreCommit => domain::HookTrigger::PreCommit,
        HookBindingTrigger::PostCommit => domain::HookTrigger::PostCommit,
    }
}

fn filter_of(filter: HookBindingFilter) -> HookFilter {
    HookFilter {
        folder: filter.folder_id.map(NodeId::from_uuid),
        mime_types: filter.mime_types,
        min_size: filter.min_size,
        max_size: filter.max_size,
    }
}

fn binding_dto(binding: domain::HookBinding) -> HookBinding {
    let filter = binding.filter;
    HookBinding {
        id: binding.id.as_uuid(),
        component_id: binding.component.as_uuid(),
        // Bindings are never stored with the `test` trigger.
        trigger: match binding.trigger {
            domain::HookTrigger::PostCommit => HookBindingTrigger::PostCommit,
            domain::HookTrigger::PreCommit | domain::HookTrigger::Test => {
                HookBindingTrigger::PreCommit
            }
        },
        filter: HookBindingFilter {
            folder_id: filter.folder.map(|f| f.as_uuid()),
            mime_types: filter.mime_types,
            min_size: filter.min_size,
            max_size: filter.max_size,
        },
        priority: binding.priority,
        enabled: binding.enabled,
        fail_open: binding.fail_open,
        created_at: binding.created_at,
        updated_at: binding.updated_at,
    }
}
