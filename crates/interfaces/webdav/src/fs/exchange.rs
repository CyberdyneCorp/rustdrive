//! What one request's filesystem calls share with the pipeline around dav-server.

use std::sync::{Arc, Mutex, PoisonError};

use axum::body::Body;
use axum::extract::Request;
use axum::http::Method;
use axum::http::header::CONTENT_TYPE;
use axum::response::Response;
use dav_server::fs::FsError;
use rustdrive_application::{AppError, ErrorCode};

use crate::handler::{error_response, fs_error};

/// The media type stored for a PUT without a `Content-Type`, as over REST.
const DEFAULT_MIME_TYPE: &str = "application/octet-stream";

/// The request's media type, and the failure that must decide its answer.
///
/// dav-server turns every filesystem error into a status of its own, and `FsError` has neither
/// `503` nor `423`, and its `403` has no body. Each error therefore passes [`Exchange::fail`], which keeps the ones that
/// must reach the client as they are; [`Exchange::finish`] then answers with the most serious
/// kept one instead of dav-server's response. An unavailable dependency wins over a lock, and
/// a lock over an upload hook's rejection (a `403` carrying the hook's reason), so an
/// undetermined answer is never reported as anything but `503`.
///
/// dav-server does much of its work while its response body streams (PROPFIND reads each
/// listing and its properties there), so `finish` reads the whole body before deciding: a
/// listing a failed check cut short is never sent as a complete one. GET is the exception: its
/// body is the file, read from storage as it streams, and a failure there ends the stream with
/// an error, which no client takes for the whole file.
#[derive(Debug, Clone, Default)]
pub struct Exchange {
    content_type: Option<String>,
    failure: Arc<Mutex<Option<AppError>>>,
}

impl Exchange {
    /// The exchange of `req`.
    pub fn of(req: &Request) -> Self {
        let content_type = req
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned);
        Self {
            content_type,
            failure: Arc::default(),
        }
    }

    /// The media type a PUT stores: the request's `Content-Type`, or `application/octet-stream`.
    pub(crate) fn content_type(&self) -> String {
        self.content_type
            .clone()
            .unwrap_or_else(|| DEFAULT_MIME_TYPE.to_owned())
    }

    /// dav-server's error for `err`, keeping `err` when it must decide the answer.
    pub(crate) fn fail(&self, err: &AppError) -> FsError {
        // The kept copy drops the figures, so `error_response` never counts it again.
        rustdrive_application::quota::metrics::count_refusal("dav", err);
        let mapped = fs_error(err);
        if mapped == FsError::GeneralFailure && severity(err.code()) == 0 {
            tracing::error!(error = %err, "webdav filesystem call failed");
        }
        let mut kept = self.failure.lock().unwrap_or_else(PoisonError::into_inner);
        let current = kept.as_ref().map_or(0, |e| severity(e.code()));
        if severity(err.code()) > current {
            *kept = Some(AppError::new(err.code(), err.detail().to_owned()));
        }
        mapped
    }

    /// dav-server's response `res` to a `method` request, or the answer for the kept failure.
    pub async fn finish(&self, method: &Method, res: Response) -> Response {
        if method == Method::GET {
            return self.decide(res);
        }
        let (parts, body) = res.into_parts();
        match axum::body::to_bytes(body, usize::MAX).await {
            Ok(bytes) => self.decide(Response::from_parts(parts, Body::from(bytes))),
            Err(err) => {
                let failure = AppError::internal(format!("writing the WebDAV response: {err}"));
                self.fail(&failure);
                error_response(&failure)
            }
        }
    }

    fn decide(&self, res: Response) -> Response {
        let kept = self
            .failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        match kept {
            Some(err) => error_response(&err),
            None => res,
        }
    }
}

/// How much a failure must decide the answer: 0 for failures dav-server reports faithfully.
fn severity(code: ErrorCode) -> u8 {
    match code {
        code if code.is_unavailable() => 3,
        ErrorCode::Locked => 2,
        // Refusals whose body must carry their reason as plain text.
        ErrorCode::HookRejected | ErrorCode::QuotaExceeded | ErrorCode::Retained => 1,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;
    use axum::response::IntoResponse;

    use super::*;

    fn ok() -> Response {
        (StatusCode::MULTI_STATUS, "listing").into_response()
    }

    #[tokio::test]
    async fn plain_failures_leave_dav_servers_answer() {
        let exchange = Exchange::default();
        assert_eq!(exchange.fail(&AppError::not_found()), FsError::NotFound);
        let propfind = Method::from_bytes(b"PROPFIND").unwrap();
        let res = exchange.finish(&propfind, ok()).await;
        assert_eq!(res.status(), StatusCode::MULTI_STATUS);
    }

    #[tokio::test]
    async fn an_unavailable_dependency_is_503_whatever_dav_server_answered() {
        let exchange = Exchange::default();
        let locked = AppError::new(ErrorCode::Locked, "locked");
        assert_eq!(exchange.fail(&locked), FsError::Forbidden);
        assert_eq!(
            exchange.fail(&AppError::unavailable("authz")),
            FsError::GeneralFailure
        );
        exchange.fail(&locked);
        let res = exchange.finish(&Method::GET, ok()).await;
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn a_lock_conflict_is_423() {
        let exchange = Exchange::default();
        exchange.fail(&AppError::new(ErrorCode::Locked, "locked"));
        let res = exchange.finish(&Method::PUT, StatusCode::FORBIDDEN.into_response());
        assert_eq!(res.await.status(), StatusCode::LOCKED);
    }

    #[tokio::test]
    async fn a_hook_rejection_is_403_with_the_hooks_reason() {
        let exchange = Exchange::default();
        let rejected = AppError::hook_rejected("missing invoice number");
        assert_eq!(exchange.fail(&rejected), FsError::Forbidden);
        let res = exchange
            .finish(&Method::PUT, StatusCode::FORBIDDEN.into_response())
            .await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&body[..], b"missing invoice number");
    }

    #[tokio::test]
    async fn kept_content_is_403_with_its_generic_reason() {
        let exchange = Exchange::default();
        assert_eq!(exchange.fail(&AppError::retained()), FsError::Forbidden);
        let res = exchange
            .finish(&Method::DELETE, StatusCode::FORBIDDEN.into_response())
            .await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let reason = b"this content is kept by your organization's retention rules";
        assert_eq!(&body[..], reason);
    }

    #[tokio::test]
    async fn a_lock_or_an_outage_outranks_a_hook_rejection() {
        let exchange = Exchange::default();
        exchange.fail(&AppError::new(ErrorCode::Locked, "locked"));
        exchange.fail(&AppError::hook_rejected("no"));
        let res = exchange.finish(&Method::PUT, StatusCode::FORBIDDEN.into_response());
        assert_eq!(res.await.status(), StatusCode::LOCKED);

        let exchange = Exchange::default();
        exchange.fail(&AppError::hook_rejected("no"));
        exchange.fail(&AppError::unavailable("hooks"));
        let res = exchange.finish(&Method::PUT, StatusCode::FORBIDDEN.into_response());
        assert_eq!(res.await.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn the_content_type_defaults_to_octet_stream() {
        let req = Request::builder()
            .header(CONTENT_TYPE, "text/markdown")
            .body(Body::empty())
            .unwrap();
        assert_eq!(Exchange::of(&req).content_type(), "text/markdown");
        let req = Request::new(Body::empty());
        assert_eq!(Exchange::of(&req).content_type(), DEFAULT_MIME_TYPE);
    }
}
