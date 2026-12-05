//! `SigV4` through the credential authenticator (task 2.1, decisions C2, C4 and C5 of D-4a.6).
//!
//! s3s verifies the signature with the secret [`CredentialAuth`] returns; an operation then
//! turns the verified access key into a [`Principal`] with [`principal`]. Unsigned requests never
//! get this far: s3s refuses them with `403 AccessDenied` once an `S3Auth` is set.
//!
//! s3s compares signatures without telling the authenticator, so the router reports every
//! `SignatureDoesNotMatch` answer through [`report_signature_failure`], and the authenticator
//! counts it in the failure limits (C5).
//!
//! Each request runs inside [`RequestInfo::scope`]: its client address (the peer, or through
//! `api.trusted_proxies` the address a trusted proxy forwarded, by the API's `client_ip` rule
//! that the binary passes in as a [`ClientIpResolver`]) fills [`Presented::client_ip`] for the
//! per-IP failure limit, and its request ID (`x-amz-request-id`, also sent back) reaches the
//! principal's context for logs and audit. s3s's `S3Auth` gets only the access key, so the
//! request's details travel in a task-local.

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, Request};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use rustdrive_application::credentials::Principal;
use rustdrive_application::ports::{CredentialAuthenticator, Presented};
use s3s::auth::{S3Auth, SecretKey};
use s3s::{S3Request, S3Result, s3_error};

use crate::service::{S3Gateway, s3_error};

/// The `S3Auth` of the gateway: secrets come from the [`CredentialAuthenticator`].
#[derive(Clone)]
pub struct CredentialAuth {
    credentials: Arc<dyn CredentialAuthenticator>,
}

impl fmt::Debug for CredentialAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialAuth").finish_non_exhaustive()
    }
}

impl CredentialAuth {
    pub fn new(credentials: Arc<dyn CredentialAuthenticator>) -> Self {
        Self { credentials }
    }
}

/// The client address of a request that arrived from `peer` with `headers`. The binary passes
/// the API's rule (`rustdrive_http::client_ip::resolve` over `api.trusted_proxies`); without
/// one, the peer is the client.
pub type ClientIpResolver = Arc<dyn Fn(IpAddr, &HeaderMap) -> IpAddr + Send + Sync>;

/// The response header carrying the request ID, as S3 names it.
pub const REQUEST_ID_HEADER: &str = "x-amz-request-id";

/// What the operations of one request need to know about it besides its input.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestInfo {
    pub client_ip: Option<IpAddr>,
    pub request_id: Option<String>,
}

tokio::task_local! {
    static REQUEST: RequestInfo;
}

impl RequestInfo {
    /// The details of `req`: its client address (when the connection recorded its peer) and a
    /// fresh request ID.
    pub fn of(req: &Request, resolve: Option<&ClientIpResolver>) -> Self {
        let peer = req
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(addr)| addr.ip());
        let client_ip = peer.map(|peer| match resolve {
            Some(resolve) => resolve(peer, req.headers()),
            None => peer,
        });
        Self {
            client_ip,
            request_id: Some(uuid::Uuid::new_v4().to_string()),
        }
    }

    /// Runs `fut` as the request described by `self`.
    pub async fn scope<F: Future>(self, fut: F) -> F::Output {
        REQUEST.scope(self, fut).await
    }

    /// The details of the request being served; empty outside [`Self::scope`].
    pub fn current() -> Self {
        REQUEST.try_with(Clone::clone).unwrap_or_default()
    }

    /// Adds the request ID header to `res`.
    pub(crate) fn stamp(&self, mut res: Response) -> Response {
        let value = self
            .request_id
            .as_deref()
            .and_then(|id| HeaderValue::from_str(id).ok());
        if let Some(value) = value {
            res.headers_mut().insert(REQUEST_ID_HEADER, value);
        }
        res
    }
}

/// The largest error body read to find its code; s3s error documents are a few hundred bytes.
const ERROR_BODY_LIMIT: usize = 64 * 1024;

/// What the request presented as `access_key`, from the request being served.
fn presented(access_key: &str) -> Presented {
    Presented {
        key_id: access_key.to_owned(),
        client_ip: RequestInfo::current().client_ip,
    }
}

#[async_trait]
impl S3Auth for CredentialAuth {
    async fn get_secret_key(&self, access_key: &str) -> S3Result<SecretKey> {
        let secret = self
            .credentials
            .s3_secret(&presented(access_key))
            .await
            .map_err(|err| s3_error(&err))?;
        Ok(SecretKey::from(secret.expose()))
    }
}

/// The principal of the request's verified access key, carrying the request's ID.
pub async fn principal<T>(gateway: &S3Gateway, req: &S3Request<T>) -> S3Result<Principal> {
    let credentials = req
        .credentials
        .as_ref()
        .ok_or_else(|| s3_error!(AccessDenied))?;
    let principal = gateway
        .credentials
        .s3_principal(&presented(&credentials.access_key))
        .await
        .map_err(|err| s3_error(&err))?;
    Ok(principal.for_request(RequestInfo::current().request_id))
}

/// The access key ID a signed request names: `Credential=<id>/...` in a `SigV4` `Authorization`
/// header, or the `X-Amz-Credential` query parameter of a presigned URL.
pub(crate) fn signing_key_id(req: &Request) -> Option<String> {
    let header = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once("Credential=").map(|(_, rest)| rest));
    let query = req.uri().query().and_then(|q| {
        q.split('&')
            .find_map(|pair| pair.strip_prefix("X-Amz-Credential="))
    });
    let credential = header.or(query)?;
    let end = credential.find(['/', '%']).unwrap_or(credential.len());
    let key = &credential[..end];
    (!key.is_empty()).then(|| key.to_owned())
}

/// Reports `res` to the authenticator when it is a `SignatureDoesNotMatch` answer to a request
/// signed by `key_id` (decision C5), and returns it unchanged. A failed report is logged, never
/// turned into another answer: the next request's secret lookup enforces the limit.
pub(crate) async fn report_signature_failure(
    credentials: &dyn CredentialAuthenticator,
    key_id: Option<String>,
    res: Response,
) -> Response {
    let Some(key_id) = key_id.filter(|_| res.status() == StatusCode::FORBIDDEN) else {
        return res;
    };
    let (parts, body) = res.into_parts();
    let Ok(bytes) = to_bytes(body, ERROR_BODY_LIMIT).await else {
        tracing::warn!("an s3 403 body could not be read");
        return Response::from_parts(parts, Body::empty());
    };
    if contains(&bytes, b"<Code>SignatureDoesNotMatch</Code>") {
        count_failure(credentials, &key_id).await;
    }
    Response::from_parts(parts, Body::from(bytes))
}

async fn count_failure(credentials: &dyn CredentialAuthenticator, key_id: &str) {
    if let Err(err) = credentials.s3_signature_failed(&presented(key_id)).await {
        tracing::warn!(error = %err, "an s3 signature failure was not counted");
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(uri: &str, authorization: Option<&str>) -> Request {
        let mut builder = Request::builder().uri(uri);
        if let Some(value) = authorization {
            builder = builder.header("authorization", value);
        }
        builder.body(Body::empty()).unwrap_or_default()
    }

    #[test]
    fn the_key_id_comes_from_the_header_or_the_presigned_query() {
        let header = "AWS4-HMAC-SHA256 Credential=RDKABC/20261205/us-east-1/s3/aws4_request, \
                      SignedHeaders=host, Signature=00";
        assert_eq!(
            signing_key_id(&request("/b/k", Some(header))).as_deref(),
            Some("RDKABC")
        );
        let presigned = "/b/k?X-Amz-Algorithm=AWS4-HMAC-SHA256\
                         &X-Amz-Credential=RDKXYZ%2F20261205%2Fus-east-1%2Fs3%2Faws4_request";
        assert_eq!(
            signing_key_id(&request(presigned, None)).as_deref(),
            Some("RDKXYZ")
        );
        assert_eq!(signing_key_id(&request("/b/k", None)), None);
        assert_eq!(
            signing_key_id(&request("/", Some("AWS4-HMAC-SHA256 Credential=/x"))),
            None
        );
    }

    fn from_peer(peer: &str, forwarded: Option<&str>) -> Request {
        let mut req = request("/", None);
        let addr: SocketAddr = format!("{peer}:4000")
            .parse()
            .unwrap_or_else(|_| unreachable!());
        req.extensions_mut().insert(ConnectInfo(addr));
        if let Some(value) = forwarded {
            let value = HeaderValue::from_str(value).unwrap_or_else(|_| unreachable!());
            req.headers_mut().insert("x-forwarded-for", value);
        }
        req
    }

    #[test]
    fn the_client_is_the_peer_unless_the_resolver_says_otherwise() {
        let req = from_peer("10.0.0.1", Some("198.51.100.4"));
        let plain = RequestInfo::of(&req, None);
        assert_eq!(plain.client_ip, "10.0.0.1".parse().ok());
        let resolver: ClientIpResolver = Arc::new(|peer, headers| {
            headers
                .get("x-forwarded-for")
                .and_then(|v| v.to_str().ok()?.parse().ok())
                .unwrap_or(peer)
        });
        let proxied = RequestInfo::of(&req, Some(&resolver));
        assert_eq!(proxied.client_ip, "198.51.100.4".parse().ok());
        assert_eq!(RequestInfo::of(&request("/", None), None).client_ip, None);
        assert_ne!(plain.request_id, proxied.request_id, "one ID per request");
    }

    #[tokio::test]
    async fn presented_credentials_carry_the_served_requests_client() {
        assert_eq!(presented("RDK").client_ip, None, "outside a request");
        let info = RequestInfo::of(&from_peer("203.0.113.9", None), None);
        let ip = info
            .clone()
            .scope(async { presented("RDK").client_ip })
            .await;
        assert_eq!(ip, info.client_ip);
    }
}
