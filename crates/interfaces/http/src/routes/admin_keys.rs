//! Key rotation and crypto-shredding. Needs scope `rustdrive:admin` and the `drive.admin.keys`
//! permission (403 otherwise, recorded as an `authz.denied` event).

use axum::extract::State;
use rustdrive_api_types::admin::{
    KeyRotation, KeyStatus, RotationState, ShredRequest, ShredTarget,
};
use rustdrive_application::usecases::keys::{self, ShredTarget as Target};
use rustdrive_domain::{self as domain, TenantId, VersionId};

use super::prelude::*;
use crate::auth::AdminKeys;
use crate::state::AppState;

/// The tenant's KEK versions and the latest rotation.
#[utoipa::path(
    get,
    path = "/v1/admin/keys",
    tag = "admin",
    operation_id = "keyStatus",
    responses(
        (status = 200, description = "Key status", body = KeyStatus),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn key_status(
    State(state): State<AppState>,
    caller: RequireScope<Admin, AdminKeys>,
) -> ApiResult<Json<KeyStatus>> {
    let status = keys::status(&state.services, &caller.ctx).await?;
    Ok(Json(KeyStatus {
        active_kek_version: status.active_version.0,
        cipher: status.cipher.as_str().to_owned(),
        rotation: status.rotation.map(rotation_dto),
    }))
}

/// Start rotating the tenant KEK: a resumable job re-wraps every DEK.
// While a rotation runs, this resumes it (queues its job again if it died) and returns it.
#[utoipa::path(
    post,
    path = "/v1/admin/keys/rotate",
    tag = "admin",
    operation_id = "rotateKeys",
    responses(
        (status = 202, description = "Rotation started", body = KeyRotation),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn rotate_keys(
    State(state): State<AppState>,
    caller: RequireScope<Admin, AdminKeys>,
) -> ApiResult<(StatusCode, Json<KeyRotation>)> {
    let rotation = keys::rotate(&state.services, &caller.ctx).await?;
    Ok((StatusCode::ACCEPTED, Json(rotation_dto(rotation))))
}

/// Crypto-shred a blob's DEK or the whole tenant's KEK. Irreversible; audited.
#[utoipa::path(
    post,
    path = "/v1/admin/keys/shred",
    tag = "admin",
    operation_id = "shredKeys",
    request_body = ShredRequest,
    responses(
        (status = 204, description = "Shredded"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn shred(
    State(state): State<AppState>,
    caller: RequireScope<Admin, AdminKeys>,
    ApiJson(request): ApiJson<ShredRequest>,
) -> ApiResult<StatusCode> {
    let target = shred_target(&request)?;
    keys::shred(&state.services, &caller.ctx, target).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn shred_target(request: &ShredRequest) -> Result<Target, ApiError> {
    let missing = |field: &str| {
        ApiError::from(rustdrive_application::AppError::invalid(format!(
            "`{field}` is required for this target"
        )))
    };
    match request.target {
        ShredTarget::Blob => request
            .version_id
            .map(|id| Target::Blob {
                version: VersionId::from_uuid(id),
            })
            .ok_or_else(|| missing("versionId")),
        ShredTarget::Tenant => request
            .confirm_tenant_id
            .map(|id| Target::Tenant {
                confirm: TenantId::from_uuid(id),
            })
            .ok_or_else(|| missing("confirmTenantId")),
    }
}

fn rotation_dto(rotation: domain::KeyRotation) -> KeyRotation {
    KeyRotation {
        id: rotation.id,
        from_version: rotation.from.0,
        to_version: rotation.to.0,
        state: match rotation.state {
            domain::RotationState::Running => RotationState::Running,
            domain::RotationState::Completed => RotationState::Completed,
            domain::RotationState::Failed => RotationState::Failed,
        },
        rewrapped: rotation.rewrapped,
        started_at: rotation.started_at,
        finished_at: rotation.finished_at,
    }
}
