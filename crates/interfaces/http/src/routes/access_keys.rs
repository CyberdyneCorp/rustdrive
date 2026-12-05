//! Access keys and app passwords (owned by W2-CREDS; access-keys spec, decision C16 of
//! D-4a.6). Creating needs `rustdrive:write` and a non-guest caller, and a scope root the
//! caller can read (else 404, like any unreadable node) that is a live folder (else 400); the
//! secret is returned once. Listing shows the caller's own
//! credentials, never secrets. Revoking is for the owner, or a tenant admin with
//! `rustdrive:admin`; anyone else gets 404. Until W2-CREDS lands the handlers answer 501.
#![allow(
    clippy::unused_async,
    reason = "contract stubs: the bodies land with W2-CREDS"
)]

use rustdrive_api_types::PageQuery;
use rustdrive_api_types::access_keys::{AccessKeyList, CreateAccessKeyRequest, CreatedAccessKey};
use rustdrive_application::AppError;

use super::prelude::*;

/// Create an S3 access key or a WebDAV app password; the secret is in this response only.
#[utoipa::path(
    post,
    path = "/v1/access-keys",
    tag = "access-keys",
    operation_id = "createAccessKey",
    request_body = CreateAccessKeyRequest,
    responses(
        (status = 201, description = "The new credential and its secret", body = CreatedAccessKey),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn create_access_key(
    _caller: RequireScope<Write>,
    ApiJson(_body): ApiJson<CreateAccessKeyRequest>,
) -> ApiResult<(StatusCode, Json<CreatedAccessKey>)> {
    Err(AppError::not_implemented("access_keys.create").into())
}

/// The caller's own credentials, newest first, without secrets.
#[utoipa::path(
    get,
    path = "/v1/access-keys",
    tag = "access-keys",
    operation_id = "listAccessKeys",
    params(PageQuery),
    responses(
        (status = 200, description = "One page of credentials", body = AccessKeyList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn list_access_keys(
    _caller: RequireScope<Read>,
    ApiQuery(_query): ApiQuery<PageQuery>,
) -> ApiResult<Json<AccessKeyList>> {
    Err(AppError::not_implemented("access_keys.list").into())
}

/// Revoke a credential: its next request is refused on every node.
#[utoipa::path(
    delete,
    path = "/v1/access-keys/{id}",
    tag = "access-keys",
    operation_id = "revokeAccessKey",
    params(("id" = String, Path, description = "The key ID (`RDK...`)")),
    responses(
        (status = 204, description = "Revoked"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn revoke_access_key(
    _caller: RequireScope<Write>,
    ApiPath(_id): ApiPath<String>,
) -> ApiResult<StatusCode> {
    Err(AppError::not_implemented("access_keys.revoke").into())
}
