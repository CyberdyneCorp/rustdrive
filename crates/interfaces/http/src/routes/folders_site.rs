//! Publishing a folder as a website (owned by W2-SITES-CORE; site-publishing spec, decisions
//! C8 and C15 to C19 of phase 6). Publishing, republishing and unpublishing need
//! `rustdrive:write`, `drive.site.publish` and manage access to the folder (404 when the
//! caller cannot read it, 403 when it can but lacks either); reading the folder's site needs
//! `rustdrive:read` and read access. The first publish call answers a preview with a
//! confirmation token and publishes nothing. The rules live in
//! `rustdrive_application::usecases::sites`.

use axum::extract::State;
use axum::http::header::CACHE_CONTROL;
use axum::response::{IntoResponse, Response};
use rustdrive_api_types::sites::{
    self as dto, PublishSiteRequest, Site, SitePreview, UnpublishedSite,
};
use rustdrive_application::usecases::sites::list::{SiteView, get_folder_site as get_site};
use rustdrive_application::usecases::sites::publish::{
    self as uc, PublishOutcome, PublishSite as PublishCommand,
};
use rustdrive_application::usecases::sites::unpublish;
use rustdrive_domain::{NodeId, SiteState, SiteTarget};

use super::prelude::*;
use crate::auth::PublishSite;
use crate::publishing::PublishingPorts;
use crate::state::AppState;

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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write, PublishSite>,
    PublishingPorts(publishing): PublishingPorts,
    ApiPath(folder_id): ApiPath<Uuid>,
    ApiJson(body): ApiJson<PublishSiteRequest>,
) -> ApiResult<Response> {
    let cmd = PublishCommand {
        folder: NodeId::from_uuid(folder_id),
        target: target(body.target),
        slug: body.slug,
        custom_domain: body.custom_domain,
        spa_fallback: body.spa_fallback,
        listings: body.listings,
        csp: body.csp,
        arns_name: body.arns_name,
        confirmation_token: body.confirmation_token,
    };
    let response = match uc::publish_site(&app.services, &publishing, &ctx, cmd).await? {
        PublishOutcome::Preview(preview) => {
            // The token is single-use and bound to the caller: no cache may keep it.
            let no_store = [(CACHE_CONTROL, "no-store")];
            (StatusCode::OK, no_store, Json(preview_dto(preview))).into_response()
        }
        PublishOutcome::Published(view) => {
            (StatusCode::CREATED, Json(site_dto(*view))).into_response()
        }
    };
    Ok(response)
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    ApiPath(folder_id): ApiPath<Uuid>,
) -> ApiResult<Json<Site>> {
    let view = get_site(&app.services, &ctx, NodeId::from_uuid(folder_id)).await?;
    Ok(Json(site_dto(view)))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write, PublishSite>,
    ApiPath(folder_id): ApiPath<Uuid>,
) -> ApiResult<Json<UnpublishedSite>> {
    let folder = NodeId::from_uuid(folder_id);
    let done = unpublish::unpublish_site(&app.services, &ctx, folder).await?;
    Ok(Json(UnpublishedSite {
        site: site_dto(done.site),
        notice: done.notice.to_owned(),
    }))
}

fn target(target: dto::SiteTarget) -> SiteTarget {
    match target {
        dto::SiteTarget::Rustdrive => SiteTarget::Rustdrive,
        dto::SiteTarget::Ipfs => SiteTarget::Ipfs,
        dto::SiteTarget::Arweave => SiteTarget::Arweave,
    }
}

fn target_dto(target: SiteTarget) -> dto::SiteTarget {
    match target {
        SiteTarget::Rustdrive => dto::SiteTarget::Rustdrive,
        SiteTarget::Ipfs => dto::SiteTarget::Ipfs,
        SiteTarget::Arweave => dto::SiteTarget::Arweave,
    }
}

fn state_dto(state: SiteState) -> dto::SiteState {
    match state {
        SiteState::Building => dto::SiteState::Building,
        SiteState::Published => dto::SiteState::Published,
        SiteState::Failed => dto::SiteState::Failed,
        SiteState::Unpublished => dto::SiteState::Unpublished,
    }
}

fn preview_dto(preview: uc::SitePreview) -> SitePreview {
    SitePreview {
        permanent: preview.permanent(),
        target: target_dto(preview.target),
        slug: preview.slug.as_str().to_owned(),
        url: preview.url,
        file_count: preview.file_count,
        total_bytes: preview.total_bytes,
        skipped: preview.skipped,
        cost: preview.cost.map(|c| c.to_string()),
        notice: preview.notice,
        confirmation_token: preview.token.token,
        expires_at: preview.token.expires_at,
    }
}

/// The API shape of a site (also the sites list's).
pub(crate) fn site_dto(view: SiteView) -> Site {
    let site = view.site;
    Site {
        id: site.id.as_uuid(),
        folder_id: site.folder.as_uuid(),
        slug: site.slug.as_str().to_owned(),
        target: target_dto(site.target),
        state: state_dto(site.state),
        url: view.url,
        snapshot_id: site.current_snapshot.map(|s| s.as_uuid()),
        file_count: view.file_count,
        spa_fallback: site.spa_fallback,
        listings: site.listings,
        custom_domain: site.custom_domain,
        dnslink_record: view.dnslink_record,
        ipns_name: site.ipns_name.map(|n| n.as_str().to_owned()),
        ipfs_root_cid: site.ipfs_root_cid.map(|c| c.as_str().to_owned()),
        arweave_manifest_id: site.arweave_manifest_id.map(|a| a.as_str().to_owned()),
        arns_name: site.arns_name,
        published_by: site.published_by.as_str().to_owned(),
        published_at: site.published_at,
        unpublished_at: site.unpublished_at,
    }
}
