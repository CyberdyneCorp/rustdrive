//! The `X-Rustdrive-Consistency` layer (phase 7, decision S7): a response whose request
//! committed carries the primary's WAL position, and a read runs at the consistency its token
//! asks for. The database is stood in for: a handler notes a commit as the Postgres adapter
//! does, and the WAL position comes from a stub.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::routing::get;
use http_body_util::BodyExt;
use rustdrive_application::consistency;
use rustdrive_application::ports::WalPositions;
use rustdrive_application::{AppError, ReadConsistency, WalPosition};
use rustdrive_http::consistency::{HEADER, layer};
use tower::ServiceExt;

/// The primary's position, or a database that cannot answer.
#[derive(Debug)]
struct Positions(Option<u64>);

#[async_trait]
impl WalPositions for Positions {
    async fn current(&self) -> Result<WalPosition, AppError> {
        self.0
            .map(WalPosition::new)
            .ok_or_else(|| AppError::unavailable("the database is unavailable"))
    }
}

/// The consistency the handler's reads would use, as text.
async fn seen() -> String {
    format!("{:?}", consistency::current())
}

/// A handler that writes: it commits, as `PgTx::commit` notes, then reads.
async fn wrote() -> (StatusCode, String) {
    consistency::note_commit();
    (StatusCode::CREATED, seen().await)
}

fn app(positions: Option<u64>) -> Router {
    let router = Router::new()
        .route("/read", get(seen).post(seen))
        .route("/write", get(wrote).post(wrote).delete(wrote));
    layer(router, Some(Arc::new(Positions(positions))))
}

async fn send(
    app: Router,
    method: Method,
    path: &str,
    token: Option<&str>,
) -> (StatusCode, Option<String>, String) {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        request = request.header(HEADER, token);
    }
    let response = app
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let token = response
        .headers()
        .get(HEADER)
        .map(|v| v.to_str().unwrap().to_owned());
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, token, String::from_utf8(body.to_vec()).unwrap())
}

#[tokio::test]
async fn a_request_that_committed_gets_the_primary_position_whatever_its_method() {
    for method in [Method::POST, Method::DELETE, Method::GET] {
        let (status, token, _) = send(app(Some(0x16_B374_D848)), method, "/write", None).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(token.as_deref(), Some("16/B374D848"));
    }
}

#[tokio::test]
async fn a_request_that_wrote_nothing_gets_no_token() {
    for method in [Method::GET, Method::POST] {
        let (_, token, _) = send(app(Some(7)), method, "/read", None).await;
        assert_eq!(token, None);
    }
}

#[tokio::test]
async fn reads_run_at_the_consistency_their_token_asks_for() {
    let cases = [
        (Method::GET, None, ReadConsistency::Eventual),
        (
            Method::GET,
            Some("1/A"),
            ReadConsistency::AtLeast(WalPosition::new(0x1_0000_000A)),
        ),
        (
            Method::GET,
            Some("not-a-position"),
            ReadConsistency::Primary,
        ),
        (Method::POST, Some("1/A"), ReadConsistency::Primary),
        (Method::POST, None, ReadConsistency::Primary),
    ];
    for (method, token, expected) in cases {
        let (_, _, body) = send(app(Some(1)), method.clone(), "/read", token).await;
        assert_eq!(body, format!("{expected:?}"), "{method} {token:?}");
    }
}

#[tokio::test]
async fn after_its_own_commit_a_request_reads_the_primary() {
    let (_, _, body) = send(app(Some(1)), Method::GET, "/write", Some("1/A")).await;
    assert_eq!(body, format!("{:?}", ReadConsistency::Primary));
}

#[tokio::test]
async fn without_a_replica_the_layer_is_not_mounted() {
    let router = Router::new().route("/write", get(wrote));
    let (_, token, body) = send(layer(router, None), Method::GET, "/write", Some("1/A")).await;
    assert_eq!(token, None);
    assert_eq!(body, format!("{:?}", ReadConsistency::Primary));
}

#[tokio::test]
async fn a_position_the_database_cannot_give_leaves_the_write_answer_unchanged() {
    let (status, token, _) = send(app(None), Method::POST, "/write", None).await;
    assert_eq!((status, token), (StatusCode::CREATED, None));
}
