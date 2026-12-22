//! The caller's "Shared with me" listing (owned by W3-SHARING): nodes granted to the caller
//! directly, through a group, or to the organization, newest share first.

use rustdrive_api_types::PageQuery;
use rustdrive_api_types::sharing::{SharedItem, SharedWithMeList};
use std::collections::BTreeSet;

use rustdrive_application::Services;
use rustdrive_application::usecases::ai::describable;
use rustdrive_application::usecases::sharing::shared_with_me::{self as uc, SharedNode};
use rustdrive_application::usecases::tree::NodeView;
use rustdrive_domain::NodeId;

use super::files::file_dto;
use super::permissions::{page_request, role_dto, subject_type};
use super::prelude::*;
use crate::conventions::{PageTokens, QueryBinding};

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
    RequireScope { ctx, services, .. }: RequireScope<Read>,
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<SharedWithMeList>> {
    // A token names a position in the caller's own listing.
    let binding =
        QueryBinding::new("sharing.shared_with_me").param("subject", ctx.subject.as_str());
    let now = services.clock.now();
    let page = page_request(&tokens, &ctx, &binding, query, now)?;
    let shared = uc::shared_with_me(&services, &ctx, &page).await?;
    let describable = describable(&services, &ctx, shared.items.iter().map(|i| &i.node)).await;
    Ok(Json(SharedWithMeList {
        next_page_token: shared
            .next
            .map(|c| tokens.sign(ctx.tenant, &binding, &c, now))
            .transpose()?,
        truncated: shared.truncated,
        items: shared
            .items
            .into_iter()
            .map(|item| item_dto(&services, item, &describable))
            .collect(),
    }))
}

fn item_dto(services: &Services, shared: SharedNode, describable: &BTreeSet<NodeId>) -> SharedItem {
    let view = NodeView {
        node: shared.node,
        starred: shared.starred,
    };
    let can_describe = describable.contains(&view.node.id);
    SharedItem {
        file: file_dto(services, &view, can_describe),
        role: role_dto(shared.role),
        via: subject_type(shared.via),
        shared_by: Some(shared.shared_by.as_str().to_owned()),
        shared_at: shared.shared_at,
    }
}
