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
//! W2-S3-READ owns this file: it fills [`Presented::client_ip`] from the peer address and
//! `api.trusted_proxies` (the API's `client_ip` rules) and adds request IDs.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::StatusCode;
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

/// The largest error body read to find its code; s3s error documents are a few hundred bytes.
const ERROR_BODY_LIMIT: usize = 64 * 1024;

fn presented(access_key: &str) -> Presented {
    Presented {
        key_id: access_key.to_owned(),
        client_ip: None,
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

/// The principal of the request's verified access key.
pub async fn principal<T>(gateway: &S3Gateway, req: &S3Request<T>) -> S3Result<Principal> {
    let credentials = req
        .credentials
        .as_ref()
        .ok_or_else(|| s3_error!(AccessDenied))?;
    gateway
        .credentials
        .s3_principal(&presented(&credentials.access_key))
        .await
        .map_err(|err| s3_error(&err))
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
}
