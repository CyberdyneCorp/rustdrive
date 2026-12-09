//! `GET /v1/files/{id}/content`: streamed downloads with one byte range, entity tags, `If-None-Match`,
//! `If-Range`, 410 for shredded content, an aborted body on integrity failure, and the download
//! byte counter on the metrics endpoint.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::usecases::download::testing::{SeededFile, corrupt_segment, seed_file};
use rustdrive_application::{ErrorCode, UnitOfWork};
use rustdrive_domain::EventKind;
use rustdrive_http::{ApiState, AppState, router};
use serde_json::Value;
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const MALLORY: &str = "mallory-token";
/// 100 bytes in 16-byte segments: seven segments, the last one 4 bytes.
const SEGMENT: u32 = 16;

struct Api {
    world: FakeWorld,
    app: axum::Router,
    file: SeededFile,
    data: Vec<u8>,
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect()
}

/// A file whose first version is `b"old content"` and whose current one is 100 bytes.
async fn api() -> Api {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, world.ctx("alice"));
    auth.insert(MALLORY, world.ctx("mallory"));
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    let (_, root) = world.personal_drive("alice").await;
    let data = pattern(100);
    let file = seed_file(
        &world,
        &root,
        "report v2.txt",
        &[b"old content", &data],
        SEGMENT,
    )
    .await;
    Api {
        world,
        app: router(health, state),
        file,
        data,
    }
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    /// `Err` when the body ended with an error (the connection would be cut).
    body: Result<Vec<u8>, String>,
}

impl Reply {
    fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", |v| v.to_str().unwrap())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(self.body.as_ref().unwrap()).unwrap()
    }
}

impl Api {
    fn path(&self) -> String {
        format!("/v1/files/{}/content", self.file.node.id)
    }

    async fn get(&self, path: &str, token: &str, headers: &[(&str, &str)]) -> Reply {
        self.send(Method::GET, path, token, headers).await
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        token: &str,
        headers: &[(&str, &str)],
    ) -> Reply {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {token}"));
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        let res = self
            .app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let body = match res.into_body().collect().await {
            Ok(collected) => Ok(collected.to_bytes().to_vec()),
            Err(e) => Err(e.to_string()),
        };
        Reply {
            status,
            headers,
            body,
        }
    }

    async fn download(&self, headers: &[(&str, &str)]) -> Reply {
        self.get(&self.path(), ALICE, headers).await
    }
}

#[tokio::test]
async fn whole_file_streams_with_its_headers() {
    let api = api().await;
    let reply = api.download(&[]).await;

    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.body.as_deref().unwrap(), api.data);
    assert_eq!(reply.header("content-length"), "100");
    assert_eq!(reply.header("content-type"), "text/plain");
    assert_eq!(reply.header("accept-ranges"), "bytes");
    assert_eq!(reply.header("x-content-type-options"), "nosniff");
    assert_eq!(
        reply.header("content-disposition"),
        "attachment; filename*=UTF-8''report%20v2.txt"
    );
    assert!(reply.header("etag").starts_with('"'));
    assert!(reply.headers.get("content-range").is_none());
}

#[tokio::test]
async fn single_ranges_answer_206_with_content_range() {
    let api = api().await;
    let cases = [
        ("bytes=-10", 90..100, "bytes 90-99/100"),
        ("bytes=10-40", 10..41, "bytes 10-40/100"),
        ("bytes=96-", 96..100, "bytes 96-99/100"),
        ("bytes=0-0", 0..1, "bytes 0-0/100"),
        ("bytes=50-5000", 50..100, "bytes 50-99/100"),
        ("bytes=-1000", 0..100, "bytes 0-99/100"),
    ];
    for (range, expected, content_range) in cases {
        let reply = api.download(&[("range", range)]).await;
        assert_eq!(reply.status, StatusCode::PARTIAL_CONTENT, "{range}");
        assert_eq!(reply.header("content-range"), content_range, "{range}");
        assert_eq!(
            reply.header("content-length"),
            (expected.end - expected.start).to_string()
        );
        assert_eq!(reply.body.unwrap(), api.data[expected], "{range}");
    }
}

#[tokio::test]
async fn an_unsatisfiable_range_is_416_with_the_size() {
    let api = api().await;
    for range in ["bytes=100-", "bytes=200-300", "bytes=-0"] {
        let reply = api.download(&[("range", range)]).await;
        assert_eq!(reply.status, StatusCode::RANGE_NOT_SATISFIABLE, "{range}");
        assert_eq!(reply.header("content-range"), "bytes */100");
        assert_eq!(reply.header("content-type"), "application/problem+json");
        assert_eq!(reply.json()["code"], "range_not_satisfiable");
    }
}

#[tokio::test]
async fn ranges_it_does_not_serve_are_ignored() {
    let api = api().await;
    for range in ["bytes=0-1,5-6", "items=0-1", "bytes=9-3", "nonsense"] {
        let reply = api.download(&[("range", range)]).await;
        assert_eq!(reply.status, StatusCode::OK, "{range}");
        assert_eq!(reply.body.unwrap(), api.data, "{range}");
    }
}

#[tokio::test]
async fn if_none_match_with_the_current_tag_is_304_without_reading_storage() {
    let api = api().await;
    let etag = api.download(&[]).await.header("etag").to_owned();
    let gets = api.world.blobs.calls().gets;

    let reply = api.download(&[("if-none-match", &etag)]).await;
    assert_eq!(reply.status, StatusCode::NOT_MODIFIED);
    assert_eq!(reply.header("etag"), etag);
    // RFC 9110 section 15.4.5: a 304 carries the Cache-Control a 200 would have.
    assert_eq!(reply.header("cache-control"), "private, no-cache");
    assert_eq!(reply.body.unwrap(), b"");
    assert_eq!(api.world.blobs.calls().gets, gets, "no blob read for a 304");

    let reply = api.download(&[("if-none-match", "\"other\"")]).await;
    assert_eq!(reply.status, StatusCode::OK);
}

#[tokio::test]
async fn head_answers_the_get_headers_without_reading_storage() {
    let api = api().await;
    let full = api.download(&[]).await;
    let ranged = api.download(&[("range", "bytes=-10")]).await;
    let gets = api.world.blobs.calls().gets;

    let head = api.send(Method::HEAD, &api.path(), ALICE, &[]).await;
    assert_eq!(head.status, StatusCode::OK);
    assert_eq!(head.body.as_deref().unwrap(), b"");
    for name in ["content-length", "content-type", "etag", "cache-control"] {
        assert_eq!(head.header(name), full.header(name), "{name}");
    }

    let head = api
        .send(Method::HEAD, &api.path(), ALICE, &[("range", "bytes=-10")])
        .await;
    assert_eq!(head.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(head.header("content-range"), ranged.header("content-range"));
    assert_eq!(head.header("content-length"), "10");

    let head = api
        .send(Method::HEAD, &api.path(), ALICE, &[("range", "bytes=100-")])
        .await;
    assert_eq!(head.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(head.header("content-range"), "bytes */100");

    assert_eq!(
        api.world.blobs.calls().gets,
        gets,
        "no blob read for a HEAD"
    );
}

#[tokio::test]
async fn if_match_is_left_to_the_conditional_middleware() {
    let api = api().await;
    let etag = api.download(&[]).await.header("etag").to_owned();
    let reply = api
        .download(&[("if-match", "\"stale\""), ("if-none-match", &etag)])
        .await;
    assert_eq!(reply.status, StatusCode::PRECONDITION_FAILED);
}

#[tokio::test]
async fn the_etag_names_the_version_and_if_range_with_an_old_one_sends_everything() {
    let api = api().await;
    let old = format!("{}?versionId={}", api.path(), api.file.versions[0].id);
    let old_reply = api.get(&old, ALICE, &[]).await;
    assert_eq!(old_reply.body.as_deref().unwrap(), b"old content");
    let old_etag = old_reply.header("etag").to_owned();
    let current_etag = api.download(&[]).await.header("etag").to_owned();
    assert_ne!(old_etag, current_etag);

    // Resuming after the file changed: the whole new version, 200.
    let reply = api
        .download(&[("range", "bytes=5-"), ("if-range", &old_etag)])
        .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.body.unwrap(), api.data);

    // Resuming the same version: the range.
    let reply = api
        .download(&[("range", "bytes=5-"), ("if-range", &current_etag)])
        .await;
    assert_eq!(reply.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(reply.body.unwrap(), api.data[5..]);
}

#[tokio::test]
async fn shredded_content_is_410_content_destroyed() {
    let api = api().await;
    let mut tx = api.world.uow.begin().await.unwrap();
    tx.blobs()
        .destroy(api.world.tenant(), api.file.current().blob)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let reply = api.download(&[]).await;
    assert_eq!(reply.status, StatusCode::GONE);
    assert_eq!(reply.json()["code"], ErrorCode::ContentDestroyed.as_str());
}

#[tokio::test]
async fn a_corrupted_segment_aborts_the_body_instead_of_completing_it() {
    let api = api().await;
    corrupt_segment(&api.world, api.file.current(), 3).await;

    let reply = api.download(&[]).await;
    assert_eq!(reply.status, StatusCode::OK, "headers were already sent");
    assert_eq!(reply.header("content-length"), "100");
    assert!(reply.body.is_err(), "the body must not complete");

    let reply = api.download(&[("range", "bytes=0-47")]).await;
    assert_eq!(
        reply.body.unwrap(),
        api.data[..48],
        "undamaged segments still serve"
    );
}

#[tokio::test]
async fn a_caller_without_access_gets_404_and_an_audited_denial() {
    let api = api().await;
    let reply = api.get(&api.path(), MALLORY, &[]).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.json()["code"], "not_found");
    let denials = api.world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials.len(), 1);
    assert!(denials[0].audited);
}

#[tokio::test]
async fn a_folder_or_unknown_version_is_refused() {
    let api = api().await;
    let other = format!(
        "{}?versionId=0190a5e0-0000-7000-8000-000000000002",
        api.path()
    );
    assert_eq!(
        api.get(&other, ALICE, &[]).await.status,
        StatusCode::NOT_FOUND
    );
    let folder = format!("/v1/files/{}/content", api.file.node.parent.unwrap());
    let reply = api.get(&folder, ALICE, &[]).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
}

type Handle = Arc<axum::Router>;

/// The process-wide metrics endpoint, installed once for this test binary.
fn metrics() -> Handle {
    static ROUTER: OnceLock<Handle> = OnceLock::new();
    ROUTER
        .get_or_init(|| {
            let handle = rustdrive_http::metrics::install_recorder().unwrap();
            Arc::new(rustdrive_http::metrics::router(handle))
        })
        .clone()
}

fn counter(text: &str) -> u64 {
    text.lines()
        .find_map(|l| l.strip_prefix(r#"rustdrive_download_bytes_total{interface="api"} "#))
        .map_or(0, |v| v.trim().parse().unwrap())
}

async fn scrape(endpoint: &axum::Router) -> String {
    let res = endpoint
        .clone()
        .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(body.to_vec()).unwrap()
}

#[tokio::test]
async fn sent_bytes_appear_on_the_metrics_endpoint() {
    let endpoint = metrics();
    let api = api().await;
    let before = counter(&scrape(&endpoint).await);

    api.download(&[]).await.body.unwrap();
    api.download(&[("range", "bytes=-10")]).await.body.unwrap();

    let text = scrape(&endpoint).await;
    assert!(
        text.contains("# TYPE rustdrive_download_bytes_total counter"),
        "{text}"
    );
    assert!(counter(&text) >= before + 110, "{text}");
}
