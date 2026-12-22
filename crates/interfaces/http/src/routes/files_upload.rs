//! `POST /v1/files?uploadType=media`: simple upload of at most 32 MiB (owned by W3-UPLOAD).
//! Reached through [`super::files_post`], which carries the OpenAPI annotation.

use axum::body::Body;
use axum::http::HeaderMap;
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use futures::TryStreamExt;
use rustdrive_api_types::files::{File, FileKind, SimpleUploadQuery};
use rustdrive_application::Services;
pub(crate) use rustdrive_application::metrics::Interface;
use rustdrive_application::metrics::count_upload;
use rustdrive_application::ports::blob_store::{BlobError, ByteStream};
use rustdrive_application::usecases::ai::describable;
use rustdrive_application::usecases::upload::{self as uc, SimpleUpload, Uploaded};
use rustdrive_domain::{Node, NodeId, NodeKind};

use super::prelude::*;
use crate::conventions::{EntityTag, Tagged};

/// MIME type of content sent without a `Content-Type`.
const DEFAULT_MIME_TYPE: &str = "application/octet-stream";

pub(crate) async fn upload_file(
    RequireScope { ctx, services, .. }: RequireScope<Write>,
    ApiQuery(query): ApiQuery<SimpleUploadQuery>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<(StatusCode, Tagged<Json<File>>)> {
    let target = uc::target_from(
        query.parent_id.map(NodeId::from_uuid),
        query.name,
        query.file_id.map(NodeId::from_uuid),
    )?;
    let cmd = SimpleUpload {
        target,
        mime_type: mime_type(headers.get(CONTENT_TYPE)),
        body: counted(Interface::Api, body),
    };
    // A declared length that does not fit the quota is refused before the body is read.
    let declared = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    let uploaded = uc::simple_upload_declared(&services, &ctx, cmd, declared).await?;
    let tag = EntityTag::for_revision(uploaded.node.id.as_uuid(), uploaded.node.revision);
    let can_describe = !describable(&services, &ctx, [&uploaded.node])
        .await
        .is_empty();
    Ok((
        StatusCode::CREATED,
        Tagged(tag, Json(file_dto(&services, uploaded, can_describe))),
    ))
}

/// The content's MIME type: the request's `Content-Type` as sent, or `application/octet-stream`.
pub(crate) fn mime_type(value: Option<&axum::http::HeaderValue>) -> String {
    value
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(DEFAULT_MIME_TYPE)
        .to_owned()
}

/// The request body as a blob stream, counting the bytes read in
/// `rustdrive_upload_bytes_total{interface}`.
pub(crate) fn counted(interface: Interface, body: Body) -> ByteStream {
    let body = body
        .into_data_stream()
        .map_err(|e| BlobError::Transport(format!("reading the request body: {e}")));
    count_upload(interface, Box::pin(body))
}

/// The file an upload wrote, as the API shows it.
// TODO(W3-TREE): merge with the tree stream's node mapping once both have landed.
fn file_dto(services: &Services, uploaded: Uploaded, can_describe: bool) -> File {
    let has_thumbnail = services.settings.thumbnails.offers(&uploaded.node);
    let Uploaded { node, starred, .. } = uploaded;
    let Node {
        id,
        drive,
        parent,
        kind,
        name,
        mime_type,
        size,
        current_version,
        description,
        confidential,
        revision,
        trash,
        created_by,
        created_at,
        updated_at,
        ..
    } = node;
    let shortcut_target_id = match kind {
        NodeKind::Shortcut { target } => Some(target.as_uuid()),
        NodeKind::File | NodeKind::Folder => None,
    };
    File {
        id: id.as_uuid(),
        name: name.as_str().to_owned(),
        kind: match kind {
            NodeKind::File => FileKind::File,
            NodeKind::Folder => FileKind::Folder,
            NodeKind::Shortcut { .. } => FileKind::Shortcut,
        },
        drive_id: drive.as_uuid(),
        parent_id: parent.map(|p| p.as_uuid()),
        mime_type,
        size,
        etag: EntityTag::for_revision(id.as_uuid(), revision).to_string(),
        current_version_id: current_version.map(|v| v.as_uuid()),
        shortcut_target_id,
        description,
        starred,
        trashed: trash.is_some(),
        trashed_at: trash.map(|t| t.at),
        confidential,
        has_thumbnail,
        can_describe,
        created_by: created_by.as_str().to_owned(),
        created_at,
        modified_at: updated_at,
        labels: None,
        metadata: None,
    }
}
