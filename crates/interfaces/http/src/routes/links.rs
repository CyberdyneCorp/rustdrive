//! Share-link management (owned by W3-LINKS). The rules live in
//! `rustdrive_application::usecases::links`; this file maps HTTP to them. Every operation needs
//! `manage` on the linked node; responses never contain a link's token, except the one
//! creating it.

use axum::extract::State;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::links::{self as dto, CreateLinkRequest, CreatedShareLink, ShareLinkList};
use rustdrive_application::usecases::links::{self as uc, CreateLink};
use rustdrive_domain::{self as domain, LinkId, NodeId};

use super::files::page_request;
use super::prelude::*;
use crate::conventions::{PageTokens, QueryBinding};
use crate::state::AppState;

/// List a node's share links, newest first.
#[utoipa::path(
    get,
    path = "/v1/files/{fileId}/links",
    tag = "links",
    operation_id = "listLinks",
    params(("fileId" = Uuid, Path), PageQuery),
    responses(
        (status = 200, description = "One page of links", body = ShareLinkList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn list_links(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    tokens: PageTokens,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<ShareLinkList>> {
    let binding = QueryBinding::new("links.list").param("fileId", &id.to_string());
    let now = app.services.clock.now();
    let after = tokens.verify_opt(ctx.tenant, &binding, query.page_token.as_deref(), now)?;
    let page = page_request(after, query.page_size);
    let links = uc::list_links(&app.services, &ctx, NodeId::from_uuid(id), &page).await?;
    Ok(Json(ShareLinkList {
        next_page_token: links
            .next
            .map(|c| tokens.sign(ctx.tenant, &binding, &c, now))
            .transpose()?,
        links: links.items.iter().map(link_dto).collect(),
    }))
}

/// Create a share link. The answer carries the URL and token; nothing returns them again.
#[utoipa::path(
    post,
    path = "/v1/files/{fileId}/links",
    tag = "links",
    operation_id = "createLink",
    params(("fileId" = Uuid, Path)),
    request_body = CreateLinkRequest,
    responses(
        (status = 201, description = "The link, its URL and token", body = CreatedShareLink),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn create_link(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(body): ApiJson<CreateLinkRequest>,
) -> ApiResult<(StatusCode, Json<CreatedShareLink>)> {
    let cmd = CreateLink {
        node: NodeId::from_uuid(id),
        role: role_from_dto(body.role),
        expires_at: body.expires_at,
        password: body.password,
        max_downloads: body.max_downloads,
    };
    let created = uc::create_link(&app.services, &ctx, cmd).await?;
    Ok((
        StatusCode::CREATED,
        Json(CreatedShareLink {
            link: link_dto(&created.link),
            url: created.url,
            token: created.token,
        }),
    ))
}

/// Revoke a link; its next use on any node answers 410.
#[utoipa::path(
    delete,
    path = "/v1/links/{linkId}",
    tag = "links",
    operation_id = "revokeLink",
    params(("linkId" = Uuid, Path)),
    responses(
        (status = 204, description = "Revoked"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn revoke_link(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    uc::revoke_link(&app.services, &ctx, LinkId::from_uuid(id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) fn role_dto(role: domain::LinkRole) -> dto::LinkRole {
    match role {
        domain::LinkRole::View => dto::LinkRole::View,
        domain::LinkRole::Comment => dto::LinkRole::Comment,
        domain::LinkRole::Edit => dto::LinkRole::Edit,
    }
}

fn role_from_dto(role: dto::LinkRole) -> domain::LinkRole {
    match role {
        dto::LinkRole::View => domain::LinkRole::View,
        dto::LinkRole::Comment => domain::LinkRole::Comment,
        dto::LinkRole::Edit => domain::LinkRole::Edit,
    }
}

fn link_dto(link: &domain::ShareLink) -> dto::ShareLink {
    dto::ShareLink {
        id: link.id.as_uuid(),
        file_id: link.node.as_uuid(),
        role: role_dto(link.role),
        expires_at: link.expires_at,
        has_password: link.has_password(),
        max_downloads: link.max_downloads,
        downloads: link.downloads,
        created_by: link.created_by.as_str().to_owned(),
        created_at: link.created_at,
        revoked_at: link.revoked_at,
    }
}
