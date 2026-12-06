//! Publishing a folder as a website (owned by W2-SITES-CORE; site-publishing spec, decisions
//! C8 and C15 to C19 of phase 6). Publishing, republishing and unpublishing need
//! `rustdrive:write`, `drive.site.publish` and manage access to the folder (404 when the
//! caller cannot read it, 403 when it can but lacks either); reading the folder's site needs
//! `rustdrive:read` and read access. The first publish call answers a preview with a
//! confirmation token and publishes nothing. Until W2-SITES-CORE lands the handlers answer 501
//! once the scope and permission pass.
#![allow(
    clippy::unused_async,
    reason = "contract stubs: the bodies land with their wave-2 streams"
)]

use axum::response::Response;
use rustdrive_api_types::sites::{PublishSiteRequest, Site, SitePreview, UnpublishedSite};
use rustdrive_application::AppError;

use super::prelude::*;
use crate::auth::PublishSite;
use crate::publishing::PublishingPorts;

/// Preview, then (with the preview's token) publish the folder's current files as an
/// immutable snapshot. The files become public in plaintext (permanently on Arweave).
#[utoipa::path(
    post,
    path = "/v1/folders/{folderId}/site",
    tag = "sites",
    operation_id = "publishSite",
    params(("folderId" = Uuid, Path)),
    request_body = PublishSiteRequest,
    responses(
        (status = 200, description = "The preview and its confirmation token; nothing published", body = SitePreview),
        (status = 201, description = "The site: `published` (Rustdrive target) or `building`", body = Site),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn publish_site(
    _caller: RequireScope<Write, PublishSite>,
    _ports: PublishingPorts,
    ApiPath(_folder_id): ApiPath<Uuid>,
    ApiJson(_body): ApiJson<PublishSiteRequest>,
) -> ApiResult<Response> {
    Err(AppError::not_implemented("site.publish").into())
}

/// The folder's live site.
#[utoipa::path(
    get,
    path = "/v1/folders/{folderId}/site",
    tag = "sites",
    operation_id = "getFolderSite",
    params(("folderId" = Uuid, Path)),
    responses(
        (status = 200, description = "The site", body = Site),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn get_folder_site(
    _caller: RequireScope<Read>,
    ApiPath(_folder_id): ApiPath<Uuid>,
) -> ApiResult<Json<Site>> {
    Err(AppError::not_implemented("site.get").into())
}

/// Stop publishing the folder. What that means depends on the target; the answer says.
#[utoipa::path(
    delete,
    path = "/v1/folders/{folderId}/site",
    tag = "sites",
    operation_id = "unpublishSite",
    params(("folderId" = Uuid, Path)),
    responses(
        (status = 200, description = "The unpublished site and the target's notice", body = UnpublishedSite),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn unpublish_site(
    _caller: RequireScope<Write, PublishSite>,
    ApiPath(_folder_id): ApiPath<Uuid>,
) -> ApiResult<Json<UnpublishedSite>> {
    Err(AppError::not_implemented("site.unpublish").into())
}
