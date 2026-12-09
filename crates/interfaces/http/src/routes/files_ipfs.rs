//! IPFS pins of a file's current version (owned by W2-IPFS-PIN; ipfs-storage spec, decisions
//! C2, C3 and C7 of phase 6). Pinning and unpinning need `rustdrive:write`,
//! `drive.storage.pin_ipfs` and write access to the file: 404 when the caller cannot read it,
//! 403 when it can but lacks either. The pin carries the stored ciphertext only. With
//! `ipfs.mode = off` the routes answer 503 `unavailable` after those checks.

use axum::extract::State;
use rustdrive_api_types::storage::{IpfsPin, PinState, RemotePinState};
use rustdrive_application::usecases::ipfs::{pin, status, unpin};
use rustdrive_domain::{self as domain, NodeId};

use super::prelude::*;
use crate::auth::PinIpfs;
use crate::publishing::PublishingPorts;
use crate::state::AppState;

/// Pin the file's current version (its ciphertext) on IPFS; the pin completes in the
/// background (`ipfs.pinned` in the change feed). A version already pinned returns its pin.
#[utoipa::path(
    post,
    path = "/v1/files/{fileId}/ipfs/pin",
    tag = "storage",
    operation_id = "pinFile",
    params(("fileId" = Uuid, Path)),
    responses(
        (status = 202, description = "The pin, `pinning`", body = IpfsPin),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn pin_file(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write, PinIpfs>,
    PublishingPorts(ports): PublishingPorts,
    ApiPath(file_id): ApiPath<Uuid>,
) -> ApiResult<(StatusCode, Json<IpfsPin>)> {
    let file = NodeId::from_uuid(file_id);
    let pin = pin::request_pin(&app.services, &ports, &ctx, file).await?;
    let shredded = status::pin_shredded(&app.services, &pin).await?;
    Ok((StatusCode::ACCEPTED, Json(pin_view(pin, shredded))))
}

/// Remove Rustdrive's pin of the file (every live pin, whatever version it pins). Other IPFS
/// nodes that fetched the content may keep it. 409 when nothing is pinned.
#[utoipa::path(
    delete,
    path = "/v1/files/{fileId}/ipfs/pin",
    tag = "storage",
    operation_id = "unpinFile",
    params(("fileId" = Uuid, Path)),
    responses(
        (status = 202, description = "The pin, `unpinning` (`unpinned` when nothing was added yet)", body = IpfsPin),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn unpin_file(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write, PinIpfs>,
    PublishingPorts(ports): PublishingPorts,
    ApiPath(file_id): ApiPath<Uuid>,
) -> ApiResult<(StatusCode, Json<IpfsPin>)> {
    let file = NodeId::from_uuid(file_id);
    let pin = unpin::request_unpin(&app.services, &ports, &ctx, file).await?;
    let shredded = status::pin_shredded(&app.services, &pin).await?;
    Ok((StatusCode::ACCEPTED, Json(pin_view(pin, shredded))))
}

/// The wire form of a pin; `shredded` when its version's key was destroyed.
pub(crate) fn pin_view(pin: domain::IpfsPin, shredded: bool) -> IpfsPin {
    IpfsPin {
        version_id: pin.version.as_uuid(),
        state: pin_state(pin.state),
        cid: pin.cid.map(|c| c.as_str().to_owned()),
        reason: pin.reason,
        remote_state: pin.remote_state.map(remote_state),
        shredded,
        requested_by: pin.requested_by.as_str().to_owned(),
        updated_at: pin.updated_at,
    }
}

fn pin_state(state: domain::PinState) -> PinState {
    match state {
        domain::PinState::Pinning => PinState::Pinning,
        domain::PinState::Pinned => PinState::Pinned,
        domain::PinState::Failed => PinState::Failed,
        domain::PinState::Unpinning => PinState::Unpinning,
        domain::PinState::Unpinned => PinState::Unpinned,
    }
}

fn remote_state(state: domain::RemotePinState) -> RemotePinState {
    match state {
        domain::RemotePinState::Queued => RemotePinState::Queued,
        domain::RemotePinState::Pinning => RemotePinState::Pinning,
        domain::RemotePinState::Pinned => RemotePinState::Pinned,
        domain::RemotePinState::Failed => RemotePinState::Failed,
    }
}
