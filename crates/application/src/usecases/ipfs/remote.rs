//! Remote Pinning Service API settings and submissions (W2-IPFS-PIN, task 2.8; decisions C3,
//! C5 and C9).
//!
//! - [`get_settings`] and [`put_settings`] (`/v1/admin/ipfs/remote-pinning`) need
//!   `rustdrive:admin` and the tenant admin role. The endpoint must be `https` and pass the
//!   egress guard with the tenant allowlist, checked without connecting: a refusal is 422
//!   `egress_blocked`, a guard that cannot decide 503, never an acceptance. The token is sealed
//!   under the tenant's active KEK (associated data: tenant and KEK version) and never
//!   returned; a `PUT` without one keeps the stored token, but only for an endpoint with the
//!   stored one's origin (scheme, host and port): a token is never sent to a host it was not
//!   given for. Each `PUT` writes the hidden,
//!   audited `tenant.remote_pinning_updated` naming the endpoint's host, never the token.
//! - After a local pin the `ipfs.pin` job [`submit`]s the CID to the configured service and
//!   records the remote status on the pin row; [`refresh`] polls it; the `ipfs.unpin` job
//!   [`remove`]s it. Every call goes through the egress guard inside the remote pinning client
//!   (`RemotePinningPort`), with the tenant allowlist. A failing service never fails the local
//!   pin: the row records the remote state `failed`.

use rustdrive_domain::{
    EgressAllowlist, EventKind, IpfsPin, KekVersion, NewEvent, PinState, RemotePinState,
    RemotePinning, Role, Scope, TargetUrl, TenantId,
};
use zeroize::Zeroizing;

use super::pin::{IpfsJobPorts, schedule_remote_poll};
use crate::content::{ContentKeys, cipher_kind, crypto_err};
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::jobs::JobError;
use crate::ports::remote_pinning::{RemotePin, RemoteService};
use crate::ports::{EgressClient, EgressError, TenantRepo};
use crate::usecases::{Services, access};

/// Longest access token accepted.
const MAX_TOKEN_CHARS: usize = 4096;
/// Longest endpoint (the column's limit).
const MAX_ENDPOINT_CHARS: usize = 2048;
/// Associated-data label of a sealed remote pinning token.
const SEAL_CONTEXT_LABEL: &[u8] = b"rustdrive/v1/remote-pinning-token/";

/// `PUT /v1/admin/ipfs/remote-pinning`, as the caller sent it.
#[derive(Clone, PartialEq, Eq)]
pub struct PutSettings {
    pub endpoint: String,
    /// `None` keeps the stored token (required the first time).
    pub token: Option<String>,
    pub enabled: bool,
}

impl std::fmt::Debug for PutSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PutSettings")
            .field("endpoint", &self.endpoint)
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

/// The tenant's settings (`None` when none are configured).
pub async fn get_settings(
    s: &Services,
    ctx: &RequestContext,
) -> Result<Option<RemotePinning>, AppError> {
    authorize_admin(s, ctx, "remote_pinning.get").await?;
    let mut tx = s.uow.begin().await?;
    let settings = tx.remote_pinning_settings().get(ctx.tenant).await?;
    tx.rollback().await?;
    Ok(settings)
}

/// Checks and stores the tenant's settings and writes `tenant.remote_pinning_updated`.
pub async fn put_settings(
    s: &Services,
    egress: &dyn EgressClient,
    ctx: &RequestContext,
    cmd: PutSettings,
) -> Result<RemotePinning, AppError> {
    authorize_admin(s, ctx, "remote_pinning.put").await?;
    let endpoint = parse_endpoint(&cmd.endpoint)?;
    if let Some(token) = &cmd.token {
        check_token(token)?;
    }
    check_target(s, egress, ctx.tenant, &endpoint).await?;
    let mut tx = s.uow.begin().await?;
    let current = tx.remote_pinning_settings().get(ctx.tenant).await?;
    let (sealed_token, kek_version) = match (&cmd.token, &current) {
        (Some(token), _) => seal(&s.keys, tx.tenants(), ctx.tenant, token).await?,
        (None, Some(current)) if same_origin(&current.endpoint, endpoint.as_str()) => {
            (current.sealed_token.clone(), current.kek_version)
        }
        (None, Some(_)) => {
            return Err(AppError::invalid(
                "a token is required when the endpoint changes",
            ));
        }
        (None, None) => {
            return Err(AppError::invalid(
                "a token is required to configure a remote pinning service",
            ));
        }
    };
    let settings = RemotePinning {
        tenant: ctx.tenant,
        endpoint: endpoint.as_str().to_owned(),
        sealed_token,
        kek_version,
        enabled: cmd.enabled,
        updated_by: ctx.subject.clone(),
        updated_at: s.clock.now(),
    };
    tx.remote_pinning_settings().put(&settings).await?;
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::TenantRemotePinningUpdated,
        Some(ctx.subject.clone()),
    )
    .field("endpointHost", endpoint.host())
    .field("enabled", cmd.enabled)
    .field("tokenChanged", cmd.token.is_some());
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(settings)
}

/// `rustdrive:admin` and the tenant admin role; the denial is audited naming `operation`.
async fn authorize_admin(
    s: &Services,
    ctx: &RequestContext,
    operation: &'static str,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Admin)?;
    access::require_role_for(s, ctx, &[Role::Admin], operation).await
}

/// An `https` URL without user information, at most 2048 characters.
fn parse_endpoint(raw: &str) -> Result<TargetUrl, AppError> {
    let bad = || AppError::invalid("the endpoint must be an https:// URL");
    if raw.len() > MAX_ENDPOINT_CHARS {
        return Err(AppError::invalid("the endpoint is too long"));
    }
    let url = TargetUrl::parse(raw.trim()).map_err(|_| bad())?;
    if url.is_https() { Ok(url) } else { Err(bad()) }
}

/// Whether two endpoint URLs share scheme, host and port (compared as written, ignoring
/// case: an explicit default port counts as a different origin).
fn same_origin(a: &str, b: &str) -> bool {
    origin(a).eq_ignore_ascii_case(origin(b))
}

/// The URL up to the end of its authority (`scheme://host[:port]`).
fn origin(url: &str) -> &str {
    let authority_start = url.find("://").map_or(0, |i| i + 3);
    let end = url[authority_start..]
        .find(['/', '?'])
        .map_or(url.len(), |i| authority_start + i);
    &url[..end]
}

fn check_token(token: &str) -> Result<(), AppError> {
    let printable = token.chars().all(|c| c.is_ascii_graphic());
    if token.is_empty() || token.len() > MAX_TOKEN_CHARS || !printable {
        return Err(AppError::invalid(
            "the token must be 1 to 4096 printable ASCII characters",
        ));
    }
    Ok(())
}

/// The egress guard's verdict on `endpoint` with the tenant allowlist, without connecting.
async fn check_target(
    s: &Services,
    egress: &dyn EgressClient,
    tenant: TenantId,
    endpoint: &TargetUrl,
) -> Result<(), AppError> {
    let mut tx = s.uow.begin().await?;
    let allowlist = tx.egress_settings().allowlist(tenant).await?;
    tx.rollback().await?;
    match egress.check_target(endpoint.as_str(), &allowlist).await {
        Ok(()) => Ok(()),
        Err(EgressError::Blocked(class)) => Err(AppError::egress_blocked(class)),
        Err(err) => Err(AppError::unavailable(
            "the remote pinning endpoint could not be checked; try again",
        )
        .with_source(err)),
    }
}

/// `token` sealed with the tenant's active KEK.
async fn seal(
    keys: &ContentKeys,
    tenants: &mut dyn TenantRepo,
    tenant: TenantId,
    token: &str,
) -> Result<(Vec<u8>, KekVersion), AppError> {
    let row = tenants.get(tenant).await?.ok_or_else(AppError::not_found)?;
    let active = tenants
        .active_kek(tenant)
        .await?
        .ok_or_else(|| AppError::internal("the tenant has no active KEK"))?;
    let kek = keys.kek(&active).await?;
    let sealed = kek
        .seal(
            cipher_kind(row.cipher),
            token.as_bytes(),
            &seal_context(tenant, active.version),
        )
        .map_err(crypto_err)?;
    Ok((sealed, active.version))
}

/// The stored token in the clear, for one call.
async fn open(
    keys: &ContentKeys,
    tenants: &mut dyn TenantRepo,
    settings: &RemotePinning,
) -> Result<Zeroizing<String>, AppError> {
    let (tenant, version) = (settings.tenant, settings.kek_version);
    let row = tenants
        .kek(tenant, version)
        .await?
        .ok_or_else(|| AppError::internal(format!("KEK {version} of a tenant is missing")))?;
    let kek = keys.kek(&row).await?;
    let plain = kek
        .open(&settings.sealed_token, &seal_context(tenant, version))
        .map_err(crypto_err)?;
    let text = String::from_utf8(plain.to_vec())
        .map_err(|_| AppError::new(ErrorCode::Integrity, "a sealed token is not text"))?;
    Ok(Zeroizing::new(text))
}

fn seal_context(tenant: TenantId, version: KekVersion) -> Vec<u8> {
    [
        SEAL_CONTEXT_LABEL,
        tenant.as_uuid().as_bytes(),
        &version.0.to_be_bytes(),
    ]
    .concat()
}

/// A tenant's enabled service with its token opened, for the calls of one job.
struct OpenService {
    endpoint: String,
    token: Zeroizing<String>,
    allowlist: EgressAllowlist,
}

impl OpenService {
    fn service(&self) -> RemoteService<'_> {
        RemoteService {
            endpoint: &self.endpoint,
            token: &self.token,
            allowlist: &self.allowlist,
        }
    }
}

/// The tenant's service when one is configured and enabled.
async fn open_service(
    ports: &IpfsJobPorts,
    tenant: TenantId,
) -> Result<Option<OpenService>, AppError> {
    let mut tx = ports.uow.begin().await?;
    let settings = tx.remote_pinning_settings().get(tenant).await?;
    let Some(settings) = settings.filter(|s| s.enabled) else {
        tx.rollback().await?;
        return Ok(None);
    };
    let token = open(&ports.keys, tx.tenants(), &settings).await?;
    let allowlist = tx.egress_settings().allowlist(tenant).await?;
    tx.rollback().await?;
    Ok(Some(OpenService {
        endpoint: settings.endpoint,
        token,
        allowlist,
    }))
}

/// Submits a pinned row's CID to the tenant's service, records the answer and schedules the
/// status polls. Without a service (or a client on this node) it does nothing. The local pin
/// is done, so a settings row that cannot be opened is recorded as a failed submission rather
/// than retried (a rerun of the job finds the row `pinned` and would not submit again).
pub(super) async fn submit(ports: &IpfsJobPorts, pin: &IpfsPin) -> Result<(), JobError> {
    let (Some(client), Some(cid)) = (ports.publishing.remote_pinning.as_ref(), &pin.cid) else {
        return Ok(());
    };
    let answer = match open_service(ports, pin.tenant).await {
        Ok(None) => return Ok(()),
        Ok(Some(open)) => {
            client
                .add_pin(&open.service(), cid, &pin.id.to_string())
                .await
        }
        Err(err) => Err(err),
    };
    let pending = record(ports, pin, answer).await?;
    if pending {
        schedule_remote_poll(ports, pin).await?;
    }
    Ok(())
}

/// Asks the service for a submitted row's status and records it; `true` while the service is
/// still working on it.
pub(super) async fn refresh(ports: &IpfsJobPorts, pin: &IpfsPin) -> Result<bool, JobError> {
    let (Some(client), Some(request)) = (
        ports.publishing.remote_pinning.as_ref(),
        &pin.remote_request_id,
    ) else {
        return Ok(false);
    };
    let Some(open) = open_service(ports, pin.tenant).await? else {
        return Ok(false);
    };
    let answer = client.pin_status(&open.service(), request).await?;
    Ok(record(ports, pin, Ok(answer)).await?)
}

/// Records the service's answer on the row while it is `pinned`; `true` while pending.
async fn record(
    ports: &IpfsJobPorts,
    pin: &IpfsPin,
    answer: Result<RemotePin, AppError>,
) -> Result<bool, AppError> {
    let (state, request) = match answer {
        Ok(remote) => (remote.status, Some(remote.request_id)),
        Err(_) => (RemotePinState::Failed, pin.remote_request_id.clone()),
    };
    ports
        .transition(pin, PinState::Pinned, |row, _| {
            row.remote_state = Some(state);
            row.remote_request_id = request;
            None
        })
        .await?;
    Ok(matches!(
        state,
        RemotePinState::Queued | RemotePinState::Pinning
    ))
}

/// Removes an ended row's remote pin, best effort: a failure is not retried, and the service
/// lets its own pin lapse or the tenant removes it there.
pub(super) async fn remove(ports: &IpfsJobPorts, pin: &IpfsPin) {
    let (Some(client), Some(request)) = (
        ports.publishing.remote_pinning.as_ref(),
        &pin.remote_request_id,
    ) else {
        return;
    };
    if let Ok(Some(open)) = open_service(ports, pin.tenant).await {
        // Best effort: the local unpin has happened whatever the service answers.
        let _ = client.remove_pin(&open.service(), request).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_must_be_https_and_tokens_printable() {
        assert!(parse_endpoint("https://pins.example.com/psa").is_ok());
        for bad in [
            "http://pins.example.com",
            "ftp://x",
            "not a url",
            "https://u:p@h.example",
        ] {
            assert_eq!(
                parse_endpoint(bad).unwrap_err().code(),
                ErrorCode::InvalidRequest,
                "{bad}"
            );
        }
        assert!(parse_endpoint(&format!("https://h.example/{}", "a".repeat(2048))).is_err());
        assert!(check_token("psa-token_1").is_ok());
        for bad in ["", "has space", "line\nbreak", &"x".repeat(4097)] {
            assert!(check_token(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn put_settings_debug_hides_the_token() {
        let put = PutSettings {
            endpoint: "https://pins.example.com".into(),
            token: Some("psa-secret".into()),
            enabled: true,
        };
        assert!(!format!("{put:?}").contains("psa-secret"));
    }
}
