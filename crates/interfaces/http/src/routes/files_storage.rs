//! A file's storage state (owned by W2-IPFS-PIN; ipfs-storage and arweave-storage specs,
//! decision C2 of phase 6): `rustdrive:read` and read access (404 otherwise). `shredded` is
//! derived from the blob's state and its tenant key.

use axum::extract::State;
use rustdrive_api_types::storage::{
    ArchiveMode, ArchiveState, ArweaveArchive, FileStorage, RustfsState,
};
use rustdrive_application::usecases::ipfs::status;
use rustdrive_domain::{self as domain, NodeId};

use super::files_ipfs::pin_view;
use super::prelude::*;
use crate::state::AppState;

/// Where the file is stored: RustFS, its IPFS pins and its Arweave archives.
#[utoipa::path(
    get,
    path = "/v1/files/{fileId}/storage",
    tag = "storage",
    operation_id = "getFileStorage",
    params(("fileId" = Uuid, Path)),
    responses(
        (status = 200, description = "The storage state", body = FileStorage),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn get_file_storage(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    ApiPath(file_id): ApiPath<Uuid>,
) -> ApiResult<Json<FileStorage>> {
    let file = NodeId::from_uuid(file_id);
    let storage = status::file_storage(&app.services, &ctx, file).await?;
    Ok(Json(FileStorage {
        file_id: storage.file.as_uuid(),
        version_id: storage.version.as_uuid(),
        rustfs: RustfsState {
            present: storage.rustfs_present,
            shredded: storage.rustfs_shredded,
        },
        ipfs: storage
            .pins
            .into_iter()
            .map(|(pin, shredded)| pin_view(pin, shredded))
            .collect(),
        arweave: storage
            .archives
            .into_iter()
            .map(|(archive, shredded)| archive_view(archive, shredded))
            .collect(),
    }))
}

fn archive_view(archive: domain::ArweaveArchive, shredded: bool) -> ArweaveArchive {
    ArweaveArchive {
        id: archive.id.as_uuid(),
        version_id: archive.version.as_uuid(),
        mode: match archive.mode {
            domain::ArchiveMode::Full => ArchiveMode::Full,
            domain::ArchiveMode::Anchor => ArchiveMode::Anchor,
        },
        state: match archive.state {
            domain::ArchiveState::Pending => ArchiveState::Pending,
            domain::ArchiveState::Submitted => ArchiveState::Submitted,
            domain::ArchiveState::Confirmed => ArchiveState::Confirmed,
            domain::ArchiveState::Failed => ArchiveState::Failed,
        },
        cost: archive.cost.to_string(),
        item_id: archive.item_id.map(|id| id.as_str().to_owned()),
        bundle_tx: archive.bundle_tx.map(|id| id.as_str().to_owned()),
        confirmations: archive.confirmations,
        failed_reason: archive.failed_reason,
        shredded,
        requested_by: archive.requested_by.as_str().to_owned(),
        created_at: archive.created_at,
        updated_at: archive.updated_at,
    }
}
