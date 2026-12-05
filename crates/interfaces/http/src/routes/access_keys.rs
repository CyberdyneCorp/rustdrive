//! Access keys and app passwords (W2-CREDS; access-keys spec, decision C16 of D-4a.6).
//! Creating needs `rustdrive:write` and a non-guest caller, and a scope root the caller can
//! read (else 404, like any unreadable node) that is a live folder (else 400); the secret is
//! returned once. Listing shows the caller's own credentials, never secrets. Revoking is for
//! the owner, or a tenant admin with `rustdrive:admin`; anyone else gets 404.

use axum::extract::State;
use axum::http::HeaderName;
use axum::http::header::CACHE_CONTROL;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::access_keys::{
    AccessKey, AccessKeyKind, AccessKeyList, CreateAccessKeyRequest, CreatedAccessKey,
};
use rustdrive_application::usecases::access_keys::{self as uc, NewAccessKey};
use rustdrive_domain::{Credential, CredentialKind, NodeId};

use super::permissions::page_request;
use super::prelude::*;
use crate::conventions::{PageTokens, QueryBinding};
use crate::state::AppState;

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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiJson(body): ApiJson<CreateAccessKeyRequest>,
) -> ApiResult<(
    StatusCode,
    [(HeaderName, &'static str); 1],
    Json<CreatedAccessKey>,
)> {
    let cmd = NewAccessKey {
        kind: kind(body.kind),
        label: body.label,
        read_only: body.read_only,
        root: body.root_id.map(NodeId::from_uuid),
        expires_at: body.expires_at,
    };
    let created = uc::create_access_key(&app.services, &ctx, cmd).await?;
    let response = CreatedAccessKey {
        key: access_key_dto(created.credential),
        secret: created.secret.expose().to_owned(),
    };
    // The only copy of the secret: no cache may keep it.
    let no_store = [(CACHE_CONTROL, "no-store")];
    Ok((StatusCode::CREATED, no_store, Json(response)))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<AccessKeyList>> {
    let binding = QueryBinding::new("access_keys.list");
    let now = app.services.clock.now();
    let page = page_request(&tokens, &ctx, &binding, query, now)?;
    let keys = uc::list_access_keys(&app.services, &ctx, &page).await?;
    Ok(Json(AccessKeyList {
        next_page_token: keys
            .next
            .map(|c| tokens.sign(ctx.tenant, &binding, &c, now))
            .transpose()?,
        keys: keys.items.into_iter().map(access_key_dto).collect(),
    }))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<String>,
) -> ApiResult<StatusCode> {
    uc::revoke_access_key(&app.services, &ctx, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn kind(kind: AccessKeyKind) -> CredentialKind {
    match kind {
        AccessKeyKind::S3 => CredentialKind::S3,
        AccessKeyKind::Webdav => CredentialKind::Webdav,
    }
}

fn kind_dto(kind: CredentialKind) -> AccessKeyKind {
    match kind {
        CredentialKind::S3 => AccessKeyKind::S3,
        CredentialKind::Webdav => AccessKeyKind::Webdav,
    }
}

fn access_key_dto(credential: Credential) -> AccessKey {
    AccessKey {
        id: credential.key_id.as_str().to_owned(),
        kind: kind_dto(credential.kind),
        label: credential.label,
        read_only: credential.read_only,
        root_id: credential.root.map(|r| r.as_uuid()),
        expires_at: credential.expires_at,
        created_at: credential.created_at,
        last_used_at: credential.last_used_at,
    }
}
