//! The published-sites list (owned by W2-SITES-CORE; decision C23 of phase 6):
//! `rustdrive:read`. A tenant admin sees every site of the tenant, anyone else the sites they
//! published, newest first, unpublished ones included.

use axum::extract::State;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::sites::SiteList;
use rustdrive_application::usecases::sites::list as uc;

use super::folders_site::site_dto;
use super::permissions::page_request;
use super::prelude::*;
use crate::conventions::{PageTokens, QueryBinding};
use crate::state::AppState;

/// Published (and unpublished) sites, newest first.
#[utoipa::path(
    get,
    path = "/v1/sites",
    tag = "sites",
    operation_id = "listSites",
    params(PageQuery),
    responses(
        (status = 200, description = "One page of sites", body = SiteList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn list_sites(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<SiteList>> {
    let binding = QueryBinding::new("sites.list");
    let now = app.services.clock.now();
    let page = page_request(&tokens, &ctx, &binding, query, now)?;
    let sites = uc::list_sites(&app.services, &ctx, &page).await?;
    Ok(Json(SiteList {
        next_page_token: sites
            .next
            .map(|c| tokens.sign(ctx.tenant, &binding, &c, now))
            .transpose()?,
        sites: sites.items.into_iter().map(site_dto).collect(),
    }))
}
