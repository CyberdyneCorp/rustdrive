//! The `/dav` router and the per-request pipeline: TLS check, Basic authentication, then a
//! dav-server handler for the authenticated principal (decision C17 of D-4a.6). Also the
//! mappings from use-case errors to HTTP responses and to dav-server's `FsError`.
//!
//! dav-server's `FsError` has no `503` and no `423`, so the filesystem records such a failure
//! in the request's [`fs::Exchange`] and the response is replaced by it afterwards: an
//! unavailable dependency is never answered as a denial, a `500` or a success.
//!
//! Streams fill the modules; this file only changes if the pipeline does.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::header::{RETRY_AFTER, WWW_AUTHENTICATE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use dav_server::DavHandler;
use dav_server::davpath::DavPath;
use dav_server::fs::FsError;
use ipnet::IpNet;
use rustdrive_application::ports::CredentialAuthenticator;
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::{AppError, ErrorCode};

use crate::{auth, fs, locks, props, tls};

/// Where the endpoint is mounted.
pub const PREFIX: &str = "/dav";
/// The Basic challenge sent with every `401`.
pub const CHALLENGE: &str = "Basic realm=\"rustdrive\", charset=\"UTF-8\"";

/// The `dav.*` settings the endpoint needs (config C18).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DavSettings {
    /// Accept plain HTTP (development only; the node warns at startup, decision C13).
    pub allow_insecure_http: bool,
    /// The longest lock a client may take or refresh to (`dav.max_lock_seconds`).
    pub max_lock_seconds: u64,
    /// How far back a DELETE looks for a safe save to merge (`dav.safe_save_window_seconds`);
    /// `0` turns the merge off ([`fs`]).
    pub safe_save_window_seconds: u64,
}

impl DavSettings {
    /// `dav.safe_save_window_seconds` as a duration.
    pub fn safe_save_window(&self) -> Duration {
        Duration::from_secs(self.safe_save_window_seconds)
    }
}

/// The WebDAV endpoint over the application core. It holds the tenant router, not a
/// `Services`: a request reaches the use cases of its caller's shard once authenticated (phase
/// 8, decision T4).
#[derive(Clone)]
pub struct DavGateway {
    pub(crate) router: Arc<TenantRouter>,
    pub(crate) credentials: Arc<dyn CredentialAuthenticator>,
    pub(crate) settings: DavSettings,
    /// `api.trusted_proxies`: the proxies whose `X-Forwarded-*` headers are believed.
    pub(crate) trusted_proxies: Arc<[IpNet]>,
}

impl fmt::Debug for DavGateway {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DavGateway")
            .field("credentials", &self.credentials)
            .field("settings", &self.settings)
            .field("trusted_proxies", &self.trusted_proxies)
            .finish_non_exhaustive()
    }
}

impl DavGateway {
    pub fn new(
        router: Arc<TenantRouter>,
        credentials: Arc<dyn CredentialAuthenticator>,
        settings: DavSettings,
    ) -> Self {
        Self {
            router,
            credentials,
            settings,
            trusted_proxies: Arc::from([]),
        }
    }

    /// The gateway believing `X-Forwarded-Proto` and `X-Forwarded-For` from `proxies` only
    /// (`api.trusted_proxies`); without any, every request is plain HTTP (decision C13).
    #[must_use]
    pub fn trusting(mut self, proxies: Vec<IpNet>) -> Self {
        self.trusted_proxies = proxies.into();
        self
    }

    pub fn settings(&self) -> &DavSettings {
        &self.settings
    }

    pub(crate) fn trusted(&self) -> &[IpNet] {
        &self.trusted_proxies
    }
}

/// `/dav` and everything below it.
pub fn router(gateway: DavGateway) -> Router {
    Router::new()
        .route(PREFIX, any(handle))
        .route(&format!("{PREFIX}/"), any(handle))
        .route(&format!("{PREFIX}/{{*path}}"), any(handle))
        .with_state(gateway)
}

async fn handle(State(gateway): State<DavGateway>, mut req: Request) -> Response {
    if let Err(refused) = tls::require_tls(&gateway, &req) {
        return refused;
    }
    let principal = match auth::authenticate(&gateway, &req).await {
        Ok(principal) => principal,
        Err(err) => return error_response(&err),
    };
    if let Some(refused) = props::refuse_infinite_depth(&req) {
        return refused;
    }
    if climbs_out(&req) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let services = match gateway.router.services(principal.ctx.tenant).await {
        Ok(services) => services.shared(),
        Err(err) => return error_response(&err),
    };
    fs::prepare(&mut req);
    let locks = locks::RequestLocks::new(&gateway, services.clone(), &principal);
    match fs::CopyMove::of(&req) {
        Some(Ok(copymove)) => {
            let ls = locks.system();
            let res = fs::copy_or_move(&services, &principal, Some(ls.as_ref()), copymove).await;
            return locks.finish(res);
        }
        Some(Err(status)) => return status.into_response(),
        None => {}
    }
    let exchange = fs::Exchange::of(&req);
    let window = gateway.settings.safe_save_window();
    let filesystem = fs::NodeFs::new(services, exchange.clone(), window);
    let config = DavHandler::builder()
        .filesystem(Box::new(filesystem))
        .locksystem(locks.system())
        .strip_prefix(PREFIX)
        .allow_infinity_depth(false);
    let method = req.method().clone();
    let subject = principal.ctx.subject.to_string();
    let res = config
        .build_handler()
        .handle_guarded(req, subject, principal)
        .await;
    let res = exchange.finish(&method, res.map(Body::new)).await;
    locks.finish(res)
}

/// Whether the Request-URI's dot segments (raw or percent-encoded) climb out of `/dav`, as in
/// `/dav/../x`. Such a request is `400`, as for a COPY or MOVE source; dav-server would answer
/// `502`, which RFC 4918 keeps for a `Destination` in another namespace. Paths dav-server
/// cannot parse at all are left to it (`400`, or `403` above `/`).
fn climbs_out(req: &Request) -> bool {
    DavPath::new(req.uri().path()).is_ok_and(|mut path| path.set_prefix(PREFIX).is_err())
}

/// The HTTP response for a use-case error outside dav-server (authentication, TLS).
/// Authorization never fails open: an unavailable dependency is `503`.
pub fn error_response(err: &AppError) -> Response {
    rustdrive_application::quota::metrics::count_refusal("dav", err);
    let status = match err.code() {
        ErrorCode::Unauthenticated | ErrorCode::PasswordRequired => {
            let mut res = (StatusCode::UNAUTHORIZED, "authentication required").into_response();
            res.headers_mut()
                .insert(WWW_AUTHENTICATE, HeaderValue::from_static(CHALLENGE));
            return res;
        }
        ErrorCode::RateLimited => StatusCode::TOO_MANY_REQUESTS,
        ErrorCode::Forbidden
        | ErrorCode::InsufficientScope
        | ErrorCode::MissingOrg
        | ErrorCode::HookRejected
        // Kept by a legal hold or a retention policy; the detail says no more (retention R6).
        | ErrorCode::Retained => StatusCode::FORBIDDEN,
        ErrorCode::NotFound | ErrorCode::Quarantined => StatusCode::NOT_FOUND,
        ErrorCode::NotImplemented => StatusCode::NOT_IMPLEMENTED,
        ErrorCode::Locked => StatusCode::LOCKED,
        // RFC 4918 section 11.5; the detail names the scope and the free bytes.
        ErrorCode::QuotaExceeded => StatusCode::INSUFFICIENT_STORAGE,
        code if code.is_unavailable() => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    let detail = if status == StatusCode::INTERNAL_SERVER_ERROR {
        tracing::error!(error = %err, "webdav request failed");
        "internal error".to_owned()
    } else {
        err.detail().to_owned()
    };
    let mut res = (status, detail).into_response();
    if let Some(after) = err.retry_after() {
        res.headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from(after.as_secs()));
    }
    res
}

/// dav-server's error for a use-case error inside the filesystem. `FsError` has no `503` or
/// `423`: an unavailable dependency becomes a `500` and a lock conflict a `403`, never a
/// success; [`fs::Exchange`] then replaces the response with the `503` or `423` itself. An
/// upload hook's rejection is a `403` whose `text/plain` body [`fs::Exchange`] fills with the
/// hook's reason, as it does the generic reason of content that must be kept, and a storage-quota
/// refusal a `507` whose body names the scope.
/// Requests the tree refuses (a move across drives or into itself, a drive root, past the depth
/// limit, a trashed node) are `403`.
pub fn fs_error(err: &AppError) -> FsError {
    match err.code() {
        ErrorCode::NotFound | ErrorCode::Quarantined | ErrorCode::ContentDestroyed => {
            FsError::NotFound
        }
        ErrorCode::Forbidden
        | ErrorCode::InsufficientScope
        | ErrorCode::Locked
        | ErrorCode::HookRejected
        | ErrorCode::Retained
        | ErrorCode::InvalidRequest
        | ErrorCode::Cycle
        | ErrorCode::DepthLimit
        | ErrorCode::Conflict => FsError::Forbidden,
        ErrorCode::NameConflict => FsError::Exists,
        ErrorCode::PayloadTooLarge => FsError::TooLarge,
        ErrorCode::QuotaExceeded => FsError::InsufficientStorage,
        ErrorCode::NotImplemented => FsError::NotImplemented,
        _ => FsError::GeneralFailure,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_login_is_401_with_a_basic_challenge() {
        let res = error_response(&AppError::new(ErrorCode::Unauthenticated, "bad password"));
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(res.headers()[WWW_AUTHENTICATE], CHALLENGE);
    }

    #[test]
    fn unavailable_is_503_and_limits_carry_retry_after() {
        let res = error_response(&AppError::unavailable("roles"));
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
        let res = error_response(&AppError::rate_limited(Duration::from_secs(7)));
        assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(res.headers()[RETRY_AFTER], "7");
    }

    #[test]
    fn a_moving_tenant_or_an_unreachable_shard_is_a_retryable_503() {
        for err in [AppError::tenant_moving(), AppError::shard_unavailable()] {
            let res = error_response(&err);
            assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE, "{err}");
            assert_eq!(res.headers()[RETRY_AFTER], "5", "{err}");
        }
    }

    #[test]
    fn filesystem_errors_never_turn_into_success() {
        assert_eq!(fs_error(&AppError::not_found()), FsError::NotFound);
        assert_eq!(fs_error(&AppError::forbidden("no")), FsError::Forbidden);
        assert_eq!(
            fs_error(&AppError::unavailable("authz")),
            FsError::GeneralFailure
        );
        assert_eq!(
            fs_error(&AppError::hook_rejected("no invoice number")),
            FsError::Forbidden
        );
    }

    #[tokio::test]
    async fn a_quota_refusal_is_507_with_the_reason_as_plain_text() {
        let refusal = rustdrive_domain::Refusal {
            scope: rustdrive_domain::QuotaScope::User,
            limit_bytes: 10,
            used_bytes: 8,
            required_bytes: 5,
        };
        let err = AppError::quota_exceeded(refusal);
        assert_eq!(fs_error(&err), FsError::InsufficientStorage);
        let res = error_response(&err);
        assert_eq!(res.status(), StatusCode::INSUFFICIENT_STORAGE);
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("your storage cap"), "{text}");
        assert!(text.contains("2 of 10 bytes free"), "{text}");
    }

    #[tokio::test]
    async fn kept_content_is_403_with_a_reason_that_names_no_hold() {
        let err = AppError::retained();
        assert_eq!(fs_error(&err), FsError::Forbidden);
        let res = error_response(&err);
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&body),
            "this content is kept by your organization's retention rules"
        );
    }

    #[tokio::test]
    async fn a_hook_rejection_is_403_with_the_reason_as_plain_text() {
        let res = error_response(&AppError::hook_rejected("missing invoice number"));
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
        assert!(
            res.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with("text/plain")
        );
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&body[..], b"missing invoice number");
    }
}
