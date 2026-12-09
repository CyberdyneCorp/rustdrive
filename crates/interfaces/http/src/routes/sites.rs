//! The published-sites list (owned by W2-SITES-CORE; decision C23 of phase 6):
//! `rustdrive:read`. A tenant admin sees every site of the tenant, anyone else the sites they
//! published. Until W2-SITES-CORE lands the handler answers 501.
#![allow(
    clippy::unused_async,
    reason = "contract stubs: the bodies land with their wave-2 streams"
)]

use rustdrive_api_types::PageQuery;
use rustdrive_api_types::sites::SiteList;
use rustdrive_application::AppError;

use super::prelude::*;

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
    _caller: RequireScope<Read>,
    ApiQuery(_query): ApiQuery<PageQuery>,
) -> ApiResult<Json<SiteList>> {
    Err(AppError::not_implemented("sites.list").into())
}
