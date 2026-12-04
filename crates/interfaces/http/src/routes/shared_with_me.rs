//! The caller's "Shared with me" listing (owned by W3-SHARING): nodes granted to the caller
//! directly, through a group, or to the organization, newest share first.

use rustdrive_api_types::PageQuery;
use rustdrive_api_types::sharing::SharedWithMeList;

use super::prelude::*;

/// List what was shared with the caller.
#[utoipa::path(
    get,
    path = "/v1/shared-with-me",
    tag = "sharing",
    operation_id = "listSharedWithMe",
    params(PageQuery),
    responses(
        (status = 200, description = "One page of shared items", body = SharedWithMeList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn list_shared_with_me(
    _caller: RequireScope<Read>,
    ApiQuery(_query): ApiQuery<PageQuery>,
) -> ApiResult<Json<SharedWithMeList>> {
    Err(ApiError::not_implemented("sharing.shared_with_me"))
}
