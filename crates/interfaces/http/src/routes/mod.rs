//! Every `/v1` endpoint, contract first (streams.md section 1 of each phase).
//!
//! Each area has one file holding its utoipa-annotated handlers. Registration happens here only,
//! through utoipa-axum's `OpenApiRouter`, so the OpenAPI document and the router cannot drift
//! apart and a stream that implements an area edits only its own file.
#![allow(
    clippy::needless_pass_by_value,
    reason = "handlers own their extractors and the DTO mappers are passed to `map`"
)]

pub(crate) mod admin_audit;
pub(crate) mod admin_groups;
pub(crate) mod admin_jobs;
pub(crate) mod admin_keys;
pub(crate) mod annotations;
pub(crate) mod changes;
pub(crate) mod comments;
pub(crate) mod content;
pub(crate) mod drives;
pub(crate) mod file_labels;
pub(crate) mod file_requests;
pub(crate) mod files;
pub(crate) mod files_create;
pub(crate) mod files_post;
pub(crate) mod files_upload;
pub(crate) mod labels;
pub(crate) mod links;
pub(crate) mod me;
pub(crate) mod metadata;
pub(crate) mod metadata_schemas;
pub(crate) mod permissions;
pub(crate) mod request_public;
pub(crate) mod share_public;
pub(crate) mod shared_with_me;
pub(crate) mod thumbnails;
pub(crate) mod trash;
pub(crate) mod uploads;
pub(crate) mod versions;
// Phase 4a.
pub(crate) mod access_keys;
pub(crate) mod bucket_aliases;
// Phase 5.
pub(crate) mod admin_egress;
pub(crate) mod changes_watch;
pub(crate) mod hook_bindings;
pub(crate) mod hooks;
pub(crate) mod webhooks;
// Phase 6.
pub(crate) mod admin_anchoring;
pub(crate) mod admin_credits;
pub(crate) mod admin_remote_pinning;
pub(crate) mod files_arweave;
pub(crate) mod files_ipfs;
pub(crate) mod files_storage;
pub(crate) mod folders_site;
pub(crate) mod sites;
// tui-console: the read-only operator API (K12).
pub(crate) mod operator;
// Quotas and usage metering.
pub(crate) mod usage;
// Retention and legal hold.
pub(crate) mod legal_holds;
pub(crate) mod retention;
// AI insights.
pub(crate) mod admin_ai;
pub(crate) mod insights;

use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::openapi::ApiDoc;
use crate::state::AppState;

/// Imports every route file needs.
mod prelude {
    pub(crate) use axum::Json;
    pub(crate) use axum::http::StatusCode;
    pub(crate) use rustdrive_api_types::{Binary, Problem};
    pub(crate) use uuid::Uuid;

    pub(crate) use crate::auth::{Admin, Read, RequireScope, Write};
    pub(crate) use crate::error::{ApiError, ApiResult};
    pub(crate) use crate::extract::{ApiJson, ApiPath, ApiQuery};
}

type Api = OpenApiRouter<AppState>;

/// The `/v1` router together with its OpenAPI document.
pub(crate) fn api() -> Api {
    use utoipa::OpenApi as _;
    let api = OpenApiRouter::with_openapi(ApiDoc::openapi());
    let api = admin(drives_and_changes(uploads_and_versions(files(api))));
    let api = groups(public_links_and_requests(sharing(api)));
    let api = annotations_and_comments(metadata_and_labels(api));
    let api = publishing(events_and_hooks(caller(protocol_credentials(api))));
    insights(retention(usage(api)))
}

/// `/v1/operator/*` (tui-console K12): mounted by the runtime only with `operator.enabled`,
/// described by the OpenAPI document always.
pub(crate) fn operator() -> Api {
    OpenApiRouter::new()
        .routes(routes!(operator::get_overview))
        .routes(routes!(operator::list_shards))
        .routes(routes!(operator::list_tenants))
        .routes(routes!(operator::get_tenant))
        .routes(routes!(operator::list_moves))
        .routes(routes!(operator::get_move))
        .routes(routes!(operator::get_usage))
        .routes(routes!(operator::get_usage_snapshots))
        .routes(routes!(operator::get_jobs))
}

/// Phase 6: IPFS pins and storage state (W2-IPFS-PIN), Arweave archives and credits
/// (W2-ARCHIVE), checkpoint anchoring (W2-ANCHOR) and sites (W2-SITES-CORE).
fn publishing(api: Api) -> Api {
    api.routes(routes!(files_ipfs::pin_file, files_ipfs::unpin_file))
        .routes(routes!(files_storage::get_file_storage))
        .routes(routes!(files_arweave::archive_file))
        .routes(routes!(
            folders_site::publish_site,
            folders_site::get_folder_site,
            folders_site::unpublish_site
        ))
        .routes(routes!(sites::list_sites))
        .routes(routes!(
            admin_remote_pinning::get_remote_pinning,
            admin_remote_pinning::put_remote_pinning
        ))
        .routes(routes!(admin_credits::get_credits))
        .routes(routes!(
            admin_anchoring::get_audit_anchoring,
            admin_anchoring::put_audit_anchoring
        ))
}

/// Phase 5: the change stream (W2-SSE), webhooks (W2-WEBHOOKS), hooks (W2-HOOK-ADMIN) and the
/// egress allowlist (W2-EGRESS).
fn events_and_hooks(api: Api) -> Api {
    hook_routes(webhook_routes(api))
        .routes(routes!(changes_watch::watch_changes))
        .routes(routes!(
            admin_egress::get_egress_allowlist,
            admin_egress::put_egress_allowlist
        ))
}

fn webhook_routes(api: Api) -> Api {
    api.routes(routes!(webhooks::list_webhooks, webhooks::create_webhook))
        .routes(routes!(
            webhooks::get_webhook,
            webhooks::update_webhook,
            webhooks::delete_webhook
        ))
        .routes(routes!(webhooks::list_webhook_deliveries))
        .routes(routes!(webhooks::replay_webhook))
}

fn hook_routes(api: Api) -> Api {
    api.routes(routes!(
        hooks::upload_hook_component,
        hooks::list_hook_components
    ))
    .routes(routes!(hooks::get_hook_component))
    .routes(routes!(hooks::test_hook_component))
    .routes(routes!(hooks::list_hook_runs))
    .routes(routes!(
        hook_bindings::list_hook_bindings,
        hook_bindings::create_hook_binding
    ))
    .routes(routes!(
        hook_bindings::update_hook_binding,
        hook_bindings::delete_hook_binding
    ))
}

/// Phase-4b `GET /v1/me` (4b C9).
fn caller(api: Api) -> Api {
    api.routes(routes!(me::get_me))
        .routes(routes!(usage::get_usage))
}

/// Storage usage, caps, plan refresh and snapshots (quotas Q15, Q17).
fn usage(api: Api) -> Api {
    api.routes(routes!(usage::get_admin_usage))
        .routes(routes!(usage::list_user_usage))
        .routes(routes!(usage::put_user_cap, usage::delete_user_cap))
        .routes(routes!(usage::refresh_plan))
        .routes(routes!(usage::list_usage_snapshots))
}

/// AI insights of a file, whose answers nobody may keep, and the organization's consent (AI18).
fn insights(api: Api) -> Api {
    let of_a_file = Api::new()
        .routes(routes!(
            insights::get_insights,
            insights::request_insights,
            insights::delete_insights
        ))
        .layer(axum::middleware::map_response(insights::private));
    api.merge(of_a_file)
        .routes(routes!(admin_ai::get_admin_ai, admin_ai::put_admin_ai))
}

/// Retention policies and legal holds (retention R20).
fn retention(api: Api) -> Api {
    api.routes(routes!(retention::list_retention_policies))
        .routes(routes!(retention::preview_retention_policy))
        .routes(routes!(
            retention::get_retention_policy,
            retention::put_retention_policy
        ))
        .routes(routes!(retention::cancel_retention_change))
        .routes(routes!(
            legal_holds::list_legal_holds,
            legal_holds::place_legal_hold
        ))
        .routes(routes!(legal_holds::get_legal_hold))
        .routes(routes!(
            legal_holds::list_legal_hold_targets,
            legal_holds::add_legal_hold_targets
        ))
        .routes(routes!(legal_holds::release_legal_hold))
}

/// Phase-3 metadata, schemas and labels (W2-METADATA, W2-SCHEMAS, W2-LABELS).
fn metadata_and_labels(api: Api) -> Api {
    api.routes(routes!(
        metadata::get_metadata,
        metadata::put_metadata,
        metadata::patch_metadata,
        metadata::delete_metadata
    ))
    .routes(routes!(
        metadata_schemas::list_metadata_schemas,
        metadata_schemas::register_metadata_schema
    ))
    .routes(routes!(metadata_schemas::get_metadata_schema))
    .routes(routes!(labels::list_labels, labels::create_label))
    .routes(routes!(labels::update_label, labels::delete_label))
    .routes(routes!(
        file_labels::attach_label,
        file_labels::detach_label
    ))
}

/// Phase-3 annotations and comments (W2-ANNOTATIONS, W2-COMMENTS).
fn annotations_and_comments(api: Api) -> Api {
    api.routes(routes!(
        annotations::list_annotations,
        annotations::create_annotation
    ))
    .routes(routes!(
        annotations::get_annotation,
        annotations::update_annotation,
        annotations::delete_annotation
    ))
    .routes(routes!(comments::list_comments, comments::create_comment))
    .routes(routes!(
        comments::get_comment,
        comments::update_comment,
        comments::delete_comment
    ))
}

/// Phase-2 grants, share links and file requests (W3-SHARING, W3-LINKS, W3-REQUESTS).
fn sharing(api: Api) -> Api {
    api.routes(routes!(
        permissions::list_permissions,
        permissions::create_permission
    ))
    .routes(routes!(
        permissions::update_permission,
        permissions::delete_permission
    ))
    .routes(routes!(permissions::transfer_ownership))
    .routes(routes!(shared_with_me::list_shared_with_me))
    .routes(routes!(links::list_links, links::create_link))
    .routes(routes!(links::revoke_link))
    .routes(routes!(
        file_requests::list_file_requests,
        file_requests::create_file_request
    ))
    .routes(routes!(
        file_requests::update_file_request,
        file_requests::delete_file_request
    ))
}

/// The token-authenticated public routes: no bearer token, the path holds the credential.
fn public_links_and_requests(api: Api) -> Api {
    api.routes(routes!(share_public::open_link))
        .routes(routes!(share_public::download_link_content))
        .routes(routes!(share_public::link_thumbnail))
        .routes(routes!(request_public::open_file_request))
        .routes(routes!(request_public::upload_to_file_request))
}

/// Group administration (decision B5).
fn groups(api: Api) -> Api {
    api.routes(routes!(
        admin_groups::list_groups,
        admin_groups::create_group
    ))
    .routes(routes!(admin_groups::delete_group))
    .routes(routes!(admin_groups::list_group_members))
    .routes(routes!(
        admin_groups::put_group_member,
        admin_groups::remove_group_member
    ))
}

fn files(api: Api) -> Api {
    api.routes(routes!(files_post::post_files, files::list_files))
        .routes(routes!(
            files::get_file,
            files::update_file,
            files::delete_file
        ))
        .routes(routes!(files::copy_file))
        .routes(routes!(content::download))
        .routes(routes!(thumbnails::file_thumbnail))
        .routes(routes!(trash::trash_file))
        .routes(routes!(trash::restore_file))
        .routes(routes!(trash::list_trash, trash::empty_trash))
}

fn uploads_and_versions(api: Api) -> Api {
    api.routes(routes!(uploads::options_uploads, uploads::create_upload))
        .routes(routes!(
            uploads::upload_offset,
            uploads::append_chunk,
            uploads::terminate_upload
        ))
        .routes(routes!(versions::list_versions))
        .routes(routes!(
            versions::get_version,
            versions::update_version,
            versions::delete_version
        ))
        .routes(routes!(versions::restore_version))
}

fn drives_and_changes(api: Api) -> Api {
    api.routes(routes!(drives::list_drives, drives::create_drive))
        .routes(routes!(drives::get_drive, drives::update_drive))
        .routes(routes!(drives::list_members))
        .routes(routes!(drives::put_member, drives::remove_member))
        .routes(routes!(changes::start_cursor))
        .routes(routes!(changes::list_changes))
}

fn admin(api: Api) -> Api {
    api.routes(routes!(admin_audit::list_audit))
        .routes(routes!(admin_audit::export_audit))
        .routes(routes!(admin_audit::verify_audit))
        .routes(routes!(admin_keys::key_status))
        .routes(routes!(admin_keys::rotate_keys))
        .routes(routes!(admin_keys::shred))
        .routes(routes!(admin_jobs::list_jobs))
        .routes(routes!(admin_jobs::requeue_job))
}

/// Phase-4a access keys and S3 bucket aliases (W2-CREDS, W2-S3-READ).
fn protocol_credentials(api: Api) -> Api {
    api.routes(routes!(
        access_keys::list_access_keys,
        access_keys::create_access_key
    ))
    .routes(routes!(access_keys::revoke_access_key))
    .routes(routes!(
        bucket_aliases::list_bucket_aliases,
        bucket_aliases::create_bucket_alias
    ))
    .routes(routes!(bucket_aliases::delete_bucket_alias))
}
