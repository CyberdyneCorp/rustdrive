//! Wire behavior the 501 stubs cannot show: what the client sends (credentials, tenant,
//! queries, conditional and idempotency headers, tus headers) and how it reads answers
//! (success bodies, problem+json, other errors, pages, ranges). A scripted in-process server
//! records each request and replays canned answers.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method};
use axum::response::Response;
use rustdrive_client::types::ErrorCode;
use rustdrive_client::types::files::{FileList, ListFilesQuery, OrderBy, UpdateFileRequest};
use rustdrive_client::{
    ByteRange, Client, DownloadOptions, Error, NewUpload, UploadTarget, collect_all,
};
use serde_json::json;
use uuid::Uuid;

#[derive(Debug, Clone)]
struct Seen {
    method: Method,
    uri: String,
    headers: HeaderMap,
    body: Bytes,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|v| v.to_str().unwrap())
    }
}

#[derive(Debug, Clone, Default)]
struct Script {
    seen: Arc<Mutex<Vec<Seen>>>,
    answers: Arc<Mutex<VecDeque<Response>>>,
}

impl Script {
    fn answer(&self, response: Response) -> &Self {
        self.answers.lock().unwrap().push_back(response);
        self
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

async fn replay(State(script): State<Script>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    script.seen.lock().unwrap().push(Seen {
        method: parts.method,
        uri: parts.uri.to_string(),
        headers: parts.headers,
        body,
    });
    script
        .answers
        .lock()
        .unwrap()
        .pop_front()
        .expect("an answer is scripted for every request")
}

/// Serves the script on a loopback port; returns it with the server's base URL.
async fn serve() -> (Script, String) {
    let script = Script::default();
    let app = axum::Router::new()
        .fallback(replay)
        .with_state(script.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (script, format!("http://{addr}"))
}

/// A scripted server and a client with a bearer token pointed at it.
async fn scripted() -> (Script, Client) {
    let (script, base) = serve().await;
    (script, Client::new(&base).unwrap().with_token("tok"))
}

fn answer(status: u16, headers: &[(&str, &str)], body: impl Into<Body>) -> Response {
    let mut builder = Response::builder().status(status);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder.body(body.into()).unwrap()
}

fn json_answer(status: u16, value: &serde_json::Value) -> Response {
    answer(
        status,
        &[("content-type", "application/json")],
        value.to_string(),
    )
}

fn file_json(id: Uuid, name: &str) -> serde_json::Value {
    json!({
        "id": id, "name": name, "kind": "file", "driveId": Uuid::nil(), "parentId": Uuid::nil(),
        "mimeType": "text/plain", "size": 5, "etag": "\"e2\"", "currentVersionId": null,
        "shortcutTargetId": null, "description": null, "starred": false, "trashed": false,
        "trashedAt": null, "confidential": false, "createdBy": "alice",
        "createdAt": "2026-12-04T10:00:00Z", "modifiedAt": "2026-12-04T10:00:00Z"
    })
}

fn files_query(parent_id: Uuid) -> ListFilesQuery {
    ListFilesQuery {
        parent_id,
        order_by: Some(OrderBy::ModifiedTime),
        descending: Some(true),
        folders_first: None,
        trashed: None,
        page_size: Some(2),
        page_token: None,
        fields: None,
    }
}

#[tokio::test]
async fn sends_bearer_token_tenant_and_camel_case_query() {
    let (script, client) = scripted().await;
    let client = client.with_tenant("org-b");
    script.answer(json_answer(200, &json!({"files": []})));
    let parent = Uuid::from_u128(9);

    let page = client.list_files(&files_query(parent)).await.unwrap();

    assert_eq!(
        page,
        FileList {
            files: vec![],
            next_page_token: None
        }
    );
    let seen = &script.seen()[0];
    assert_eq!(seen.method, Method::GET);
    assert_eq!(
        seen.uri,
        format!("/v1/files?parentId={parent}&orderBy=modifiedTime&descending=true&pageSize=2")
    );
    assert_eq!(seen.header("authorization"), Some("Bearer tok"));
    assert_eq!(seen.header("x-rustdrive-tenant"), Some("org-b"));
}

#[tokio::test]
async fn update_sends_if_match_and_only_present_fields() {
    let (script, client) = scripted().await;
    let id = Uuid::from_u128(1);
    script.answer(json_answer(200, &file_json(id, "b")));
    let rename = UpdateFileRequest {
        name: Some("b".into()),
        ..Default::default()
    };

    let file = client
        .update_file(id, &rename, Some("\"e1\""))
        .await
        .unwrap();

    assert_eq!(file.name, "b");
    let seen = &script.seen()[0];
    assert_eq!(seen.method, Method::PATCH);
    assert_eq!(seen.header("if-match"), Some("\"e1\""));
    assert_eq!(seen.body.as_ref(), br#"{"name":"b"}"#);
}

#[tokio::test]
async fn create_sends_the_idempotency_key() {
    let (script, client) = scripted().await;
    script.answer(json_answer(
        201,
        &json!({"id": Uuid::nil(), "name": "Team", "kind": "shared", "rootId": Uuid::nil(),
                "owner": null, "access": "manage", "createdAt": "2026-12-04T10:00:00Z"}),
    ));
    let request = rustdrive_client::types::drives::CreateDriveRequest {
        name: "Team".into(),
    };

    client.create_drive(&request, Some("key-1")).await.unwrap();

    assert_eq!(script.seen()[0].header("idempotency-key"), Some("key-1"));
}

#[tokio::test]
async fn problem_json_becomes_a_typed_error_with_retry_after() {
    let (script, client) = scripted().await;
    script.answer(answer(
        503,
        &[
            ("content-type", "application/problem+json"),
            ("retry-after", "7"),
        ],
        r#"{"type":"about:blank","title":"Service Unavailable","status":503,"code":"role_claims_missing"}"#,
    ));

    let err = client.get_file(Uuid::nil()).await.unwrap_err();

    assert_eq!(err.status(), Some(503));
    assert_eq!(err.code(), Some(ErrorCode::RoleClaimsMissing));
    assert_eq!(err.retry_after(), Some(Duration::from_secs(7)));
    assert_eq!(err.problem().unwrap().title, "Service Unavailable");
}

#[tokio::test]
async fn other_error_bodies_keep_the_status() {
    let (script, client) = scripted().await;
    script.answer(answer(
        502,
        &[("content-type", "text/html")],
        "<h1>bad gateway</h1>",
    ));

    let err = client.get_file(Uuid::nil()).await.unwrap_err();

    match err {
        Error::UnexpectedStatus { status, body } => {
            assert_eq!(status, 502);
            assert_eq!(body, "<h1>bad gateway</h1>");
        }
        other => panic!("expected UnexpectedStatus, got {other:?}"),
    }
}

#[tokio::test]
async fn an_endless_error_body_is_read_only_up_to_a_cap() {
    let (script, client) = scripted().await;
    let endless =
        futures::stream::repeat_with(|| Ok::<_, std::io::Error>(Bytes::from(vec![b'x'; 8192])));
    script.answer(answer(
        502,
        &[("content-type", "text/html")],
        Body::from_stream(endless),
    ));

    let err = tokio::time::timeout(Duration::from_secs(10), client.get_file(Uuid::nil()))
        .await
        .expect("the client stops reading the error body")
        .unwrap_err();

    match err {
        Error::UnexpectedStatus { status, body } => {
            assert_eq!(status, 502);
            assert!(body.starts_with("xxx") && body.ends_with('…'), "{body}");
        }
        other => panic!("expected UnexpectedStatus, got {other:?}"),
    }
}

#[tokio::test]
async fn malformed_success_body_is_an_invalid_response() {
    let (script, client) = scripted().await;
    script.answer(json_answer(200, &json!({"unexpected": true})));

    let err = client.get_file(Uuid::nil()).await.unwrap_err();

    assert!(
        matches!(err, Error::InvalidResponse { status: 200, .. }),
        "{err:?}"
    );
}

#[tokio::test]
async fn collect_all_follows_page_tokens_to_the_last_page() {
    let (script, client) = scripted().await;
    let ids: Vec<Uuid> = (1..=5).map(Uuid::from_u128).collect();
    let page = |range: std::ops::Range<usize>, next: Option<&str>| {
        let files: Vec<_> = ids[range].iter().map(|id| file_json(*id, "f")).collect();
        json_answer(200, &json!({"files": files, "nextPageToken": next}))
    };
    script
        .answer(page(0..2, Some("p2")))
        .answer(page(2..4, Some("p3")))
        .answer(page(4..5, None));
    let query = files_query(Uuid::nil());

    let files = collect_all(|page_token| {
        let query = ListFilesQuery {
            page_token,
            ..query.clone()
        };
        let client = &client;
        async move { client.list_files(&query).await }
    })
    .await
    .unwrap();

    let got: Vec<Uuid> = files.iter().map(|f| f.id).collect();
    assert_eq!(got, ids);
    let tokens: Vec<bool> = script
        .seen()
        .iter()
        .map(|s| s.uri.contains("pageToken="))
        .collect();
    assert_eq!(tokens, [false, true, true]);
    assert!(script.seen()[2].uri.contains("pageToken=p3"));
}

async fn collect_drives_with_tokens(tokens: &[&str]) -> (Script, Result<usize, Error>) {
    let (script, client) = scripted().await;
    for token in tokens {
        script.answer(json_answer(
            200,
            &json!({"drives": [], "nextPageToken": token}),
        ));
    }
    let result = collect_all(|page_token| {
        let query = rustdrive_client::types::PageQuery {
            page_size: None,
            page_token,
        };
        let client = &client;
        async move { client.list_drives(&query).await }
    })
    .await
    .map(|drives| drives.len());
    (script, result)
}

#[tokio::test]
async fn collect_all_stops_when_the_server_repeats_a_token() {
    let (script, result) = collect_drives_with_tokens(&["same", "same"]).await;

    assert!(
        matches!(result, Err(Error::PageTokenRepeated)),
        "{result:?}"
    );
    assert_eq!(script.seen().len(), 2);
}

#[tokio::test]
async fn collect_all_stops_when_the_server_cycles_through_tokens() {
    let (script, result) = collect_drives_with_tokens(&["A", "B", "A"]).await;

    assert!(
        matches!(result, Err(Error::PageTokenRepeated)),
        "{result:?}"
    );
    assert_eq!(script.seen().len(), 3);
}

#[tokio::test]
async fn simple_upload_sends_bytes_with_the_mime_type() {
    let (script, client) = scripted().await;
    let parent = Uuid::from_u128(9);
    script.answer(json_answer(201, &file_json(Uuid::from_u128(1), "a.txt")));
    let target = UploadTarget::NewFile {
        parent_id: parent,
        name: "a b.txt".into(),
    };

    client
        .upload_file(&target, "text/plain", "hello")
        .await
        .unwrap();

    let seen = &script.seen()[0];
    assert_eq!(seen.method, Method::POST);
    assert_eq!(
        seen.uri,
        format!("/v1/files?uploadType=media&parentId={parent}&name=a+b.txt")
    );
    assert_eq!(seen.header("content-type"), Some("text/plain"));
    assert_eq!(seen.body.as_ref(), b"hello");
}

#[tokio::test]
async fn ranged_download_streams_the_partial_body() {
    let (script, client) = scripted().await;
    script.answer(answer(
        206,
        &[("content-range", "bytes 2-4/10"), ("etag", "\"v1\"")],
        "llo",
    ));
    let options = DownloadOptions {
        range: Some(ByteRange::Span { first: 2, last: 4 }),
        if_range: Some("\"v1\"".into()),
        ..Default::default()
    };

    let mut stream = client
        .download(Uuid::nil(), &options)
        .await
        .unwrap()
        .unwrap();

    assert!(stream.is_partial());
    assert_eq!(stream.content_range(), Some("bytes 2-4/10"));
    assert_eq!(stream.etag().as_deref(), Some("\"v1\""));
    let mut body = Vec::new();
    while let Some(chunk) = stream.chunk().await.unwrap() {
        body.extend_from_slice(&chunk);
    }
    assert_eq!(body, b"llo");
    let seen = &script.seen()[0];
    assert_eq!(seen.header("range"), Some("bytes=2-4"));
    assert_eq!(seen.header("if-range"), Some("\"v1\""));
}

#[tokio::test]
async fn unchanged_content_is_none() {
    let (script, client) = scripted().await;
    script.answer(answer(304, &[], Body::empty()));
    let options = DownloadOptions {
        if_none_match: Some("\"v1\"".into()),
        ..Default::default()
    };

    let result = client.download(Uuid::nil(), &options).await.unwrap();

    assert!(result.is_none());
    assert_eq!(script.seen()[0].header("if-none-match"), Some("\"v1\""));
}

#[tokio::test]
async fn unchanged_file_metadata_is_none() {
    let (script, client) = scripted().await;
    script.answer(answer(304, &[], Body::empty()));
    assert!(
        client
            .get_file_if_none_match(Uuid::nil(), "\"e1\"")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn tus_upload_round_trip_headers() {
    let (script, client) = scripted().await;
    let upload_id = Uuid::from_u128(3);
    let file_id = Uuid::from_u128(1);
    let location = format!("/v1/uploads/{upload_id}");
    let file_header = file_id.to_string();
    script
        .answer(answer(
            204,
            &[
                ("tus-version", "1.0.0"),
                ("tus-extension", "creation,termination"),
                ("tus-max-size", "5368709120"),
                ("rustdrive-chunk-multiple", "5242880"),
            ],
            Body::empty(),
        ))
        .answer(answer(201, &[("location", &location)], Body::empty()))
        .answer(answer(
            200,
            &[("upload-offset", "0"), ("upload-length", "5")],
            Body::empty(),
        ))
        .answer(answer(
            204,
            &[("upload-offset", "5"), ("rustdrive-file-id", &file_header)],
            Body::empty(),
        ));

    let caps = client.upload_options().await.unwrap();
    let id = client
        .create_upload(&NewUpload {
            target: UploadTarget::NewVersion { file_id },
            length: 5,
            mime_type: None,
        })
        .await
        .unwrap();
    let offset = client.upload_offset(id).await.unwrap();
    let ack = client
        .append_chunk(id, offset.offset, "hello")
        .await
        .unwrap();

    assert_eq!(caps.versions, ["1.0.0"]);
    assert_eq!(caps.extensions, ["creation", "termination"]);
    assert_eq!(caps.max_size, Some(5_368_709_120));
    assert_eq!(caps.chunk_multiple, Some(5_242_880));
    assert_eq!(id, upload_id);
    assert_eq!((offset.offset, offset.length), (0, Some(5)));
    assert_eq!((ack.offset, ack.file_id), (5, Some(file_id)));

    let seen = script.seen();
    assert_eq!(
        seen[0].header("tus-resumable"),
        None,
        "OPTIONS needs no version"
    );
    for s in &seen[1..] {
        assert_eq!(
            s.header("tus-resumable"),
            Some("1.0.0"),
            "{} {}",
            s.method,
            s.uri
        );
    }
    assert_eq!(seen[1].header("upload-length"), Some("5"));
    assert!(
        seen[1]
            .header("upload-metadata")
            .unwrap()
            .starts_with("fileId ")
    );
    assert_eq!(seen[3].header("upload-offset"), Some("0"));
    assert_eq!(
        seen[3].header("content-type"),
        Some("application/offset+octet-stream")
    );
    assert_eq!(seen[3].body.as_ref(), b"hello");
}

#[tokio::test]
async fn created_upload_without_location_is_an_invalid_response() {
    let (script, client) = scripted().await;
    script.answer(answer(201, &[], Body::empty()));
    let upload = NewUpload {
        target: UploadTarget::NewVersion {
            file_id: Uuid::nil(),
        },
        length: 1,
        mime_type: None,
    };

    let err = client.create_upload(&upload).await.unwrap_err();

    assert!(
        matches!(err, Error::InvalidResponse { status: 201, .. }),
        "{err:?}"
    );
}

#[tokio::test]
async fn member_subjects_are_percent_encoded_in_the_path() {
    let (script, client) = scripted().await;
    script.answer(answer(204, &[], Body::empty()));

    client
        .remove_drive_member(Uuid::nil(), "auth0|a/b")
        .await
        .unwrap();

    assert_eq!(
        script.seen()[0].uri,
        format!("/v1/drives/{}/members/auth0|a%2Fb", Uuid::nil())
    );
}

#[tokio::test]
async fn base_url_path_prefix_is_kept() {
    let (script, base) = serve().await;
    script.answer(json_answer(200, &json!({"cursor": "c1"})));
    let client = Client::new(&format!("{base}/drive/")).unwrap();

    let cursor = client.start_cursor().await.unwrap();

    assert_eq!(cursor.cursor, "c1");
    let seen = &script.seen()[0];
    assert_eq!(seen.uri, "/drive/v1/changes/start-cursor");
    assert_eq!(seen.header("authorization"), None, "no token configured");
}
