//! Error mapping through the real SDK client, against a stub S3 endpoint that returns canned
//! S3 error responses. Needs no running store.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use axum::Router;
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use rustdrive_application::{BlobError, BlobStore, ByteRange, UploadId};
use rustdrive_rustfs::{S3BlobStore, S3Settings};

const SECRET: &str = "stub-secret-value";

/// Starts a stub that answers every request with `status` and an S3 error document for `code`.
async fn stub(status: StatusCode, code: &'static str) -> S3BlobStore {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
         <Error><Code>{code}</Code><Message>stubbed</Message><RequestId>r1</RequestId></Error>"
    );
    let app = Router::new().fallback(move || {
        let body = body.clone();
        async move { (status, [(header::CONTENT_TYPE, "application/xml")], body).into_response() }
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    S3BlobStore::new(&S3Settings {
        endpoint,
        region: "us-east-1".into(),
        bucket: "stub".into(),
        access_key_id: "k".into(),
        secret_access_key: SECRET.into(),
        force_path_style: true,
        allow_http: true,
    })
    .unwrap()
}

#[tokio::test]
async fn missing_key_is_not_found() {
    let store = stub(StatusCode::NOT_FOUND, "NoSuchKey").await;
    assert!(matches!(store.get("k").await, Err(BlobError::NotFound)));
    // HEAD responses carry no body: the status alone must map.
    assert!(matches!(store.head("k").await, Err(BlobError::NotFound)));
}

#[tokio::test]
async fn bad_range_is_range_not_satisfiable() {
    let store = stub(StatusCode::RANGE_NOT_SATISFIABLE, "InvalidRange").await;
    let range = ByteRange {
        start: 10,
        end_inclusive: 20,
    };
    assert!(matches!(
        store.get_range("k", range).await,
        Err(BlobError::RangeNotSatisfiable)
    ));
}

#[tokio::test]
async fn access_denied_is_permission() {
    let store = stub(StatusCode::FORBIDDEN, "AccessDenied").await;
    assert!(matches!(
        store.delete("k").await,
        Err(BlobError::Permission(_))
    ));
    assert!(matches!(
        store.head("k").await,
        Err(BlobError::Permission(_))
    ));
}

#[tokio::test]
async fn unknown_upload_is_upload_not_found() {
    let store = stub(StatusCode::NOT_FOUND, "NoSuchUpload").await;
    let upload = UploadId("missing".into());
    assert!(matches!(
        store.complete_multipart("k", &upload, Vec::new()).await,
        Err(BlobError::UploadNotFound)
    ));
}

#[tokio::test]
async fn server_error_is_transport_without_secrets() {
    let store = stub(StatusCode::INTERNAL_SERVER_ERROR, "InternalError").await;
    match store.delete("k").await {
        Err(BlobError::Transport(message)) => assert!(!message.contains(SECRET)),
        other => panic!("expected Transport, got {other:?}"),
    }
}
