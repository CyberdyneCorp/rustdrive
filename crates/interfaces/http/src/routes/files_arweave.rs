//! Arweave archives of a file's current version (W2-ARCHIVE; arweave-storage spec, decisions
//! C8, C10 and C12 of phase 6). `rustdrive:write`, `drive.storage.arweave_upload` and write
//! access to the file. The first call answers an estimate with a confirmation token and uploads
//! nothing; the call with the token reserves the credits (402 `insufficient_credits` when
//! short) and starts the upload (202, `pending`). With `arweave.mode = off` the route answers
//! 503 `unavailable` after the access checks. The use case is
//! [`rustdrive_application::usecases::arweave::archive`].

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use rustdrive_api_types::storage::{
    ArchiveEstimate, ArchiveMode, ArchiveRequest, ArchiveState, ArweaveArchive,
};
use rustdrive_application::usecases::arweave::archive::{
    self, ArchiveInput, ArchiveOutcome, Estimate,
};
use rustdrive_domain::{self as domain, NodeId};

use super::prelude::*;
use crate::auth::ArweaveUpload;
use crate::publishing::PublishingPorts;
use crate::state::AppState;

/// Estimate, then (with the estimate's token) archive the file's current version to Arweave:
/// its ciphertext (`full`) or a proof of existence (`anchor`). Permanent.
#[utoipa::path(
    post,
    path = "/v1/files/{fileId}/arweave",
    tag = "storage",
    operation_id = "archiveFile",
    params(("fileId" = Uuid, Path)),
    request_body = ArchiveRequest,
    responses(
        (status = 200, description = "The estimate and its confirmation token; nothing uploaded", body = ArchiveEstimate),
        (status = 202, description = "The archive, `pending`", body = ArweaveArchive),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn archive_file(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write, ArweaveUpload>,
    PublishingPorts(publishing): PublishingPorts,
    ApiPath(file_id): ApiPath<Uuid>,
    ApiJson(body): ApiJson<ArchiveRequest>,
) -> ApiResult<Response> {
    let input = ArchiveInput {
        mode: mode_from_dto(body.mode),
        confirmation_token: body.confirmation_token,
    };
    let file = NodeId::from_uuid(file_id);
    let outcome = archive::archive(&app.services, &publishing, &ctx, file, input).await?;
    Ok(match outcome {
        ArchiveOutcome::Estimate(estimate) => Json(estimate_dto(estimate)).into_response(),
        ArchiveOutcome::Started(started) => {
            (StatusCode::ACCEPTED, Json(archive_dto(started, false))).into_response()
        }
    })
}

fn mode_from_dto(mode: ArchiveMode) -> domain::ArchiveMode {
    match mode {
        ArchiveMode::Full => domain::ArchiveMode::Full,
        ArchiveMode::Anchor => domain::ArchiveMode::Anchor,
    }
}

fn mode_dto(mode: domain::ArchiveMode) -> ArchiveMode {
    match mode {
        domain::ArchiveMode::Full => ArchiveMode::Full,
        domain::ArchiveMode::Anchor => ArchiveMode::Anchor,
    }
}

fn state_dto(state: domain::ArchiveState) -> ArchiveState {
    match state {
        domain::ArchiveState::Pending => ArchiveState::Pending,
        domain::ArchiveState::Submitted => ArchiveState::Submitted,
        domain::ArchiveState::Confirmed => ArchiveState::Confirmed,
        domain::ArchiveState::Failed => ArchiveState::Failed,
    }
}

fn estimate_dto(estimate: Estimate) -> ArchiveEstimate {
    ArchiveEstimate {
        mode: mode_dto(estimate.mode),
        size: estimate.size,
        cost: estimate.cost.to_string(),
        balance: estimate.balance.to_string(),
        permanent: true,
        notice: estimate.notice.to_owned(),
        confirmation_token: estimate.token.token,
        expires_at: estimate.token.expires_at,
    }
}

/// The wire form of an archive; `shredded` comes from the storage state's blob check.
pub(crate) fn archive_dto(archive: domain::ArweaveArchive, shredded: bool) -> ArweaveArchive {
    ArweaveArchive {
        id: archive.id.as_uuid(),
        version_id: archive.version.as_uuid(),
        mode: mode_dto(archive.mode),
        state: state_dto(archive.state),
        cost: archive.cost.to_string(),
        item_id: archive.item_id.map(|id| id.to_string()),
        bundle_tx: archive.bundle_tx.map(|id| id.to_string()),
        confirmations: archive.confirmations,
        failed_reason: archive.failed_reason,
        shredded,
        requested_by: archive.requested_by.as_str().to_owned(),
        created_at: archive.created_at,
        updated_at: archive.updated_at,
    }
}
