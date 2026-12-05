//! The gateway skeleton (W1-CORE): s3s refuses anonymous and badly signed requests, verifies
//! `SigV4` through the credential authenticator, and every supported operation answers
//! `501 NotImplemented` until its stream lands.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::fmt::Write as _;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, Response, StatusCode};
use hmac::{Hmac, KeyInit, Mac};
use http_body_util::BodyExt;
use rustdrive_application::credentials::CredentialScope;
use rustdrive_application::fakes::{FakeCredentialAuthenticator, FakeWorld};
use rustdrive_domain::CredentialSecret;
use rustdrive_s3::{S3Gateway, S3Settings, router};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const REGION: &str = "us-east-1";
const HOST: &str = "s3.test";

struct Harness {
    app: axum::Router,
    key: String,
    secret: String,
    authenticator: Arc<FakeCredentialAuthenticator>,
}

fn harness() -> Harness {
    let world = FakeWorld::new();
    let authenticator = Arc::new(FakeCredentialAuthenticator::default());
    let principal = world.principal("alice", CredentialScope::UNRESTRICTED);
    let secret = CredentialSecret::s3(&[7; CredentialSecret::S3_BYTES]);
    let key = principal.key_id.as_str().to_owned();
    let exposed = secret.expose().to_owned();
    authenticator.issue(principal, secret);
    let gateway = S3Gateway::new(
        Arc::new(world.services.clone()),
        authenticator.clone(),
        S3Settings {
            region: REGION.into(),
        },
    );
    Harness {
        app: router(gateway),
        key,
        secret: exposed,
        authenticator,
    }
}

fn hex_sha256(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn hmac(key: &[u8], data: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

/// A request signed with AWS Signature Version 4 (header form, signed payload). `query` is
/// already canonical (sorted, encoded).
fn signed(
    method: &str,
    path: &str,
    query: &str,
    body: &[u8],
    key: &str,
    secret: &str,
) -> Request<Body> {
    signed_in(REGION, method, path, query, body, (key, secret))
}

/// [`signed`] with the credential scope naming `region`.
fn signed_in(
    region: &str,
    method: &str,
    path: &str,
    query: &str,
    body: &[u8],
    (key, secret): (&str, &str),
) -> Request<Body> {
    let now = time::OffsetDateTime::now_utc();
    let date = format!(
        "{:04}{:02}{:02}",
        now.year(),
        u8::from(now.month()),
        now.day()
    );
    let stamp = format!(
        "{date}T{:02}{:02}{:02}Z",
        now.hour(),
        now.minute(),
        now.second()
    );
    let payload = hex_sha256(body);
    let signed_headers = "host;x-amz-content-sha256;x-amz-date";
    let canonical = format!(
        "{method}\n{path}\n{query}\nhost:{HOST}\nx-amz-content-sha256:{payload}\nx-amz-date:{stamp}\n\n{signed_headers}\n{payload}"
    );
    let scope = format!("{date}/{region}/s3/aws4_request");
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
        hex_sha256(canonical.as_bytes())
    );
    let mut signing = format!("AWS4{secret}").into_bytes();
    for part in [date.as_str(), region, "s3", "aws4_request"] {
        signing = hmac(&signing, part);
    }
    let signature = hex(&hmac(&signing, &to_sign));
    let uri = if query.is_empty() {
        path.to_owned()
    } else {
        format!("{path}?{query}")
    };
    Request::builder()
        .method(method)
        .uri(uri)
        .header("host", HOST)
        .header("x-amz-date", stamp)
        .header("x-amz-content-sha256", payload)
        .header("content-length", body.len())
        .header(
            "authorization",
            format!(
                "AWS4-HMAC-SHA256 Credential={key}/{scope}, SignedHeaders={signed_headers}, Signature={signature}"
            ),
        )
        .body(Body::from(body.to_vec()))
        .unwrap()
}

async fn send(app: &axum::Router, req: Request<Body>) -> (StatusCode, String) {
    let res: Response<Body> = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&body).into_owned())
}

#[tokio::test]
async fn anonymous_requests_are_access_denied() {
    let h = harness();
    let req = Request::get("/")
        .header("host", HOST)
        .body(Body::empty())
        .unwrap();
    let (status, body) = send(&h.app, req).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.contains("<Code>AccessDenied</Code>"), "{body}");
}

#[tokio::test]
async fn a_wrong_secret_is_signature_does_not_match() {
    let h = harness();
    let req = signed("GET", "/", "", b"", &h.key, "wrong-secret");
    let (status, body) = send(&h.app, req).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        body.contains("<Code>SignatureDoesNotMatch</Code>"),
        "{body}"
    );
}

#[tokio::test]
async fn a_wrong_secret_is_reported_to_the_authenticator_for_the_failure_limits() {
    let h = harness();
    let (status, _) = send(&h.app, signed("GET", "/", "", b"", &h.key, &h.secret)).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert!(
        h.authenticator.signature_failures().is_empty(),
        "a valid one"
    );

    let (status, body) = send(&h.app, signed("GET", "/", "", b"", &h.key, "wrong")).await;
    assert!(body.contains("SignatureDoesNotMatch"), "{status} {body}");
    let failures = h.authenticator.signature_failures();
    let keys: Vec<&str> = failures.iter().map(|p| p.key_id.as_str()).collect();
    assert_eq!(keys, [h.key.as_str()]);
}

#[tokio::test]
async fn a_signature_for_another_region_is_refused() {
    let h = harness();
    let req = signed_in("eu-west-1", "GET", "/", "", b"", (&h.key, &h.secret));
    let (status, body) = send(&h.app, req).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("AuthorizationHeaderMalformed"), "{body}");
}

#[tokio::test]
async fn an_unknown_key_is_refused() {
    let h = harness();
    let req = signed("GET", "/", "", b"", "RDKAAAAAAAAAAAAAAAAA", &h.secret);
    let (status, body) = send(&h.app, req).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.contains("<Code>InvalidAccessKeyId</Code>"), "{body}");
}

#[tokio::test]
async fn supported_operations_answer_not_implemented_until_their_stream_lands() {
    let h = harness();
    let cases = [
        ("GET", "/", "", "ListBuckets"),
        ("GET", "/personal", "list-type=2", "ListObjectsV2"),
        ("GET", "/personal/a.txt", "", "GetObject"),
        ("PUT", "/personal/a.txt", "", "PutObject"),
        (
            "POST",
            "/personal/a.txt",
            "uploads=",
            "CreateMultipartUpload",
        ),
        ("GET", "/personal/a.txt", "tagging=", "GetObjectTagging"),
    ];
    for (method, path, query, operation) in cases {
        let req = signed(method, path, query, b"", &h.key, &h.secret);
        let (status, body) = send(&h.app, req).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{operation}: {body}");
        assert!(body.contains(operation), "{operation}: {body}");
    }
}

#[tokio::test]
async fn unsupported_operations_are_not_implemented() {
    let h = harness();
    let policy = br#"{"Version":"2012-10-17","Statement":[]}"#;
    for (query, body) in [("policy=", &policy[..]), ("object-lock=", &b""[..])] {
        let req = signed("PUT", "/personal", query, body, &h.key, &h.secret);
        let (status, text) = send(&h.app, req).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{query}: {text}");
        assert!(text.contains("<Code>NotImplemented</Code>"), "{text}");
    }
}
