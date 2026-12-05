//! S3 bucket aliases (owned by W2-S3-READ; s3-api spec, decisions C6 and C16 of D-4a.6), for
//! callers with `rustdrive:admin` and the tenant admin role. Creating needs a readable folder
//! and a valid bucket name that is no drive slug and no other alias (409 `name_conflict`).
//! Until W2-S3-READ lands the handlers answer 501.
#![allow(
    clippy::unused_async,
    reason = "contract stubs: the bodies land with W2-S3-READ"
)]

use rustdrive_api_types::PageQuery;
use rustdrive_api_types::bucket_aliases::{BucketAlias, BucketAliasList, CreateBucketAliasRequest};
use rustdrive_application::AppError;

use super::prelude::*;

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
    _caller: RequireScope<Admin>,
    ApiQuery(_query): ApiQuery<PageQuery>,
) -> ApiResult<Json<BucketAliasList>> {
    Err(AppError::not_implemented("bucket_aliases.list").into())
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
    _caller: RequireScope<Admin>,
    ApiJson(_body): ApiJson<CreateBucketAliasRequest>,
) -> ApiResult<(StatusCode, Json<BucketAlias>)> {
    Err(AppError::not_implemented("bucket_aliases.create").into())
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
    _caller: RequireScope<Admin>,
    ApiPath(_name): ApiPath<String>,
) -> ApiResult<StatusCode> {
    Err(AppError::not_implemented("bucket_aliases.delete").into())
}
