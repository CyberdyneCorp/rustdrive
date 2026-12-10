//! Public file-request uploads (owned by W3-REQUESTS). The token in the path is the credential
//! ([`PublicToken`]), resolved locally, never through the `ReBAC` graph. A bearer token is
//! optional: an uploader may send one so the upload is named from their identity, and a request
//! that requires sign-in needs it (both operations declare optional `bearer` security, so
//! generated clients can send it). Uploaders never see the folder's contents.
//!
//! An upload is one streamed `POST` of the file's bytes, up to `file_requests.max_file_bytes`
//! (design D-2.7); there is no tus session.
//!
//! Unknown tokens answer 404; expired or closed requests 410 `link_gone`; requests that need
//! sign-in answer 401 without a session; uploads are rate limited per token and per client
//! (429 `rate_limited` with `Retry-After`) and refused with 413 or 415 past the request's
//! limits.
//!
//! The token is routed to its tenant's shard through the catalog (phase 8, T7). A token the
//! catalog does not know (never issued, closed or deleted) answers the 404 of an unknown
//! token; an upload with one first passes the per-client upload limit, as every upload does.
//! The shard re-checks the request's tenant against the route: a mismatch answers the same 404.

use std::marker::PhantomData;

use axum::body::Body;
use axum::extract::{FromRequestParts, State};
use axum::http::HeaderMap;
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::request::Parts;
use rustdrive_api_types::file_requests::{PublicFileRequest, RequestUploadQuery, UploadReceipt};
use rustdrive_application::tenancy::TenantServices;
use rustdrive_application::usecases::file_requests::{self as uc, RequestUploadCmd};
use rustdrive_application::{AppError, RequestContext};
use rustdrive_domain::shard::RoutingKeyKind;

use super::files_upload::{Interface, counted};
use super::prelude::*;
use crate::auth::{Authenticated, PublicToken, ScopeMarker};
use crate::state::AppState;

/// The signed-in uploader when the request carries a bearer token, else `None`. A token that
/// does not authenticate is 401, never treated as anonymous; one without scope `S` is 403.
pub(crate) struct MaybeCaller<S: ScopeMarker>(Option<RequestContext>, PhantomData<S>);

impl<S: ScopeMarker> FromRequestParts<AppState> for MaybeCaller<S> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        if !parts.headers.contains_key(AUTHORIZATION) {
            return Ok(Self(None, PhantomData));
        }
        let Authenticated(ctx) = Authenticated::from_request_parts(parts, state).await?;
        ctx.require_scope(S::SCOPE)?;
        Ok(Self(Some(ctx), PhantomData))
    }
}

/// What an uploader sees: the request's title, instructions and limits. A bearer token is
/// optional; a request that requires sign-in answers 401 without one.
#[utoipa::path(
    get,
    path = "/v1/r/{token}",
    tag = "requests",
    operation_id = "openFileRequest",
    params(("token" = String, Path, description = "The request's token")),
    security((), ("bearer" = ["rustdrive:read"])),
    responses(
        (status = 200, description = "The request", body = PublicFileRequest),
        (status = 401, description = "The request requires sign-in", body = Problem, content_type = "application/problem+json"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(crate) async fn open_file_request(
    token: PublicToken,
    State(app): State<AppState>,
    MaybeCaller(caller, _): MaybeCaller<Read>,
) -> ApiResult<Json<PublicFileRequest>> {
    let services = route(&app, &token).await?.ok_or_else(AppError::not_found)?;
    let routed_to = services.tenant();
    let request = uc::open_request(&services, caller.as_ref(), token.secret(), routed_to).await?;
    let limits = request.limits;
    Ok(Json(PublicFileRequest {
        title: request.title,
        instructions: request.instructions,
        max_file_bytes: limits.max_file_bytes,
        max_files: limits.max_files,
        max_total_bytes: limits.max_total_bytes,
        allowed_mime_types: limits.allowed_mime_types,
        require_sign_in: request.require_sign_in,
        expires_at: request.expires_at,
    }))
}

/// Upload one file to a request; the body is the file's bytes, streamed in one request. The
/// file lands in the uploader's subfolder and is quarantined until scanned. A bearer token is
/// optional; a request that requires sign-in answers 401 without one.
#[utoipa::path(
    post,
    path = "/v1/r/{token}/uploads",
    tag = "requests",
    operation_id = "uploadToFileRequest",
    params(("token" = String, Path, description = "The request's token"), RequestUploadQuery),
    request_body(content = Binary, content_type = "application/octet-stream"),
    security((), ("bearer" = ["rustdrive:write"])),
    responses(
        (status = 201, description = "The upload was received", body = UploadReceipt),
        (status = 401, description = "The request requires sign-in", body = Problem, content_type = "application/problem+json"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(crate) async fn upload_to_file_request(
    token: PublicToken,
    State(app): State<AppState>,
    MaybeCaller(caller, _): MaybeCaller<Write>,
    ApiQuery(query): ApiQuery<RequestUploadQuery>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<(StatusCode, Json<UploadReceipt>)> {
    let declared_type = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let Some(services) = route(&app, &token).await? else {
        let keyless = app.router.keyless();
        return Err(uc::unknown_request_upload(&keyless, token.client_ip)
            .await
            .into());
    };
    let cmd = RequestUploadCmd {
        secret: *token.secret(),
        client_ip: token.client_ip,
        name: query.name,
        uploader_name: query.uploader_name,
        declared_type,
        body: counted(Interface::Share, body),
        routed_to: services.tenant(),
    };
    let receipt = uc::upload_to_request(&services, caller.as_ref(), cmd).await?;
    Ok((
        StatusCode::CREATED,
        Json(UploadReceipt {
            id: receipt.id.as_uuid(),
            size: receipt.size,
            received_at: receipt.received_at,
        }),
    ))
}

/// The services of the shard holding the request; `None` for a token the catalog does not
/// know.
async fn route(app: &AppState, token: &PublicToken) -> Result<Option<TenantServices>, AppError> {
    app.route_token(RoutingKeyKind::FileRequest, token.secret())
        .await
}
