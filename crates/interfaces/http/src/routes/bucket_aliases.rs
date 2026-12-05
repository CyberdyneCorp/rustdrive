//! S3 bucket aliases (owned by W2-S3-READ; s3-api spec, decisions C6 and C16 of D-4a.6), for
//! callers with `rustdrive:admin` and the tenant admin role. Creating needs a readable folder
//! and a valid bucket name that is no drive slug and no other alias (409 `name_conflict`).
//! Every operation writes `authz.denied` when the role is missing (403 `forbidden`).

use axum::extract::State;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::bucket_aliases::{BucketAlias, BucketAliasList, CreateBucketAliasRequest};
use rustdrive_application::usecases::bucket_aliases as uc;
use rustdrive_domain::{self as domain, NodeId};

use super::permissions::page_request;
use super::prelude::*;
use crate::conventions::{PageTokens, QueryBinding};
use crate::state::AppState;

/// The tenant's bucket aliases, by name.
#[utoipa::path(
    get,
    path = "/v1/admin/bucket-aliases",
    tag = "admin",
    operation_id = "listBucketAliases",
    params(PageQuery),
    responses(
        (status = 200, description = "One page of aliases", body = BucketAliasList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn list_bucket_aliases(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin>,
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<BucketAliasList>> {
    let binding = QueryBinding::new("bucket_aliases.list");
    let now = app.services.clock.now();
    let page = page_request(&tokens, &ctx, &binding, query, now)?;
    let aliases = uc::list_bucket_aliases(&app.services, &ctx, &page).await?;
    Ok(Json(BucketAliasList {
        next_page_token: aliases
            .next
            .map(|c| tokens.sign(ctx.tenant, &binding, &c, now))
            .transpose()?,
        aliases: aliases.items.into_iter().map(alias_dto).collect(),
    }))
}

/// Map a bucket name to a folder.
#[utoipa::path(
    post,
    path = "/v1/admin/bucket-aliases",
    tag = "admin",
    operation_id = "createBucketAlias",
    request_body = CreateBucketAliasRequest,
    responses(
        (status = 201, description = "The new alias", body = BucketAlias),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn create_bucket_alias(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin>,
    ApiJson(body): ApiJson<CreateBucketAliasRequest>,
) -> ApiResult<(StatusCode, Json<BucketAlias>)> {
    let folder = NodeId::from_uuid(body.folder_id);
    let alias = uc::create_bucket_alias(&app.services, &ctx, &body.name, folder).await?;
    Ok((StatusCode::CREATED, Json(alias_dto(alias))))
}

/// Remove an alias; the folder is unchanged.
#[utoipa::path(
    delete,
    path = "/v1/admin/bucket-aliases/{name}",
    tag = "admin",
    operation_id = "deleteBucketAlias",
    params(("name" = String, Path, description = "The alias's bucket name")),
    responses(
        (status = 204, description = "Deleted"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn delete_bucket_alias(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin>,
    ApiPath(name): ApiPath<String>,
) -> ApiResult<StatusCode> {
    uc::delete_bucket_alias(&app.services, &ctx, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn alias_dto(alias: domain::BucketAlias) -> BucketAlias {
    BucketAlias {
        name: alias.name.to_string(),
        folder_id: alias.node.as_uuid(),
        created_by: alias.created_by.as_str().to_owned(),
        created_at: alias.created_at,
    }
}
