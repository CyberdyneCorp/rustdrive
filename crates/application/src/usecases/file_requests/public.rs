//! What a request token resolves to (`GET /v1/r/{token}`), and the checks every use of the
//! token passes.

use std::collections::BTreeSet;

use rustdrive_domain::shard::RoutingKeyKind;
use rustdrive_domain::{Access, FileRequest, LinkGone, Scope, TenantId};

use super::TOKEN_BYTES;
use super::token;
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::tenancy::routed_row;
use crate::usecases::Services;

/// The request behind `secret` while it accepts uploads: its title, instructions and limits
/// are all the token may read.
///
/// Fails with `not_found` for an unknown token, `link_gone` (410) when the request is closed or
/// expired, its folder is trashed or gone, or its creator can no longer write the folder,
/// `unauthenticated` (401) when it requires sign-in and `caller` is `None`, and `unavailable`
/// (503) when the creator's access cannot be checked.
///
/// `routed_to` is the tenant the catalog routed the token to (`TenantServices::tenant`),
/// `None` without a catalog: a request of another tenant answers as an unknown token (T7).
pub async fn open_request(
    s: &Services,
    caller: Option<&RequestContext>,
    secret: &[u8; TOKEN_BYTES],
    routed_to: Option<TenantId>,
) -> Result<FileRequest, AppError> {
    resolve(s, caller, secret, routed_to).await
}

/// See [`open_request`].
pub(super) async fn resolve(
    s: &Services,
    caller: Option<&RequestContext>,
    secret: &[u8; TOKEN_BYTES],
    routed_to: Option<TenantId>,
) -> Result<FileRequest, AppError> {
    let mut tx = s.uow.begin().await?;
    let request = tx
        .file_requests()
        .find_by_token(&token::hash(secret))
        .await?;
    let request = routed_row(
        request,
        |r| r.tenant,
        routed_to,
        RoutingKeyKind::FileRequest,
    )
    .ok_or_else(AppError::not_found)?;
    request
        .open_at(s.clock.now())
        .map_err(AppError::request_gone)?;
    let folder = tx.tree().get(request.tenant, request.folder).await?;
    tx.rollback().await?;
    if !folder.is_some_and(|f| f.is_folder() && !f.is_trashed()) {
        return Err(AppError::link_gone(LinkGone::NodeGone));
    }
    if request.require_sign_in && caller.is_none() {
        return Err(AppError::new(
            ErrorCode::Unauthenticated,
            "this file request requires sign-in",
        ));
    }
    creator_can_write(s, &request).await?;
    Ok(request)
}

/// The creator's continued `write` on the folder: the one `ReBAC` check of a token (B8).
async fn creator_can_write(s: &Services, request: &FileRequest) -> Result<(), AppError> {
    let creator = creator_ctx(request);
    match s.authz.node_access(&creator, request.folder).await? {
        Some(level) if level.allows(Access::Write) => Ok(()),
        _ => Err(AppError::link_gone(LinkGone::CreatorLostAccess)),
    }
}

/// The request's creator, in the request's tenant, as the context its uploads run as: the
/// files they add are created by the creator, whoever sent them.
pub(super) fn creator_ctx(request: &FileRequest) -> RequestContext {
    RequestContext {
        install_permissions: std::collections::BTreeSet::new(),
        tenant: request.tenant,
        subject: request.created_by.clone(),
        roles: BTreeSet::new(),
        permissions: BTreeSet::new(),
        scopes: BTreeSet::from([Scope::Write]),
        request_id: None,
    }
}
