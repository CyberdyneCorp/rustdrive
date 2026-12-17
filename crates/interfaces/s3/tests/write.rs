//! S3 writes end to end over the fakes (W2-S3-WRITE, tasks 2.4 to 2.7): `PutObject`,
//! `CopyObject`, `DeleteObject`, multipart uploads through two gateways sharing one store,
//! object tagging, and the unsupported operations' `501`.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, Response, StatusCode};
use futures::TryStreamExt;
use hmac::{Hmac, KeyInit, Mac};
use http_body_util::BodyExt;
use rustdrive_application::content::ContentKeys;
use rustdrive_application::content::naming::is_staging_key;
use rustdrive_application::credentials::{CredentialScope, Principal};
use rustdrive_application::error::ErrorCode;
use rustdrive_application::fakes::{FakeCredentialAuthenticator, FakeWorld};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::usecases::Services;
use rustdrive_application::usecases::download::{locate, open};
use rustdrive_application::usecases::legal_holds::{HoldOn, PlaceHold, place_hold};
use rustdrive_application::usecases::metadata::{
    Change, WriteMetadata, get_metadata, write_metadata,
};
use rustdrive_application::usecases::upload::testing::{provision_keys, upload_bytes, upload_to};
use rustdrive_domain::{CredentialSecret, EventKind, MetadataWriter, Node, NodeKind, UploadTarget};
use rustdrive_s3::{S3Gateway, S3Settings, router};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const REGION: &str = "us-east-1";
const HOST: &str = "s3.test";
const MIB: usize = 1024 * 1024;

struct Key {
    id: String,
    secret: String,
}

struct Harness {
    world: FakeWorld,
    /// Two gateways over one store, as two nodes behind a load balancer.
    nodes: [axum::Router; 2],
    alice: Key,
    reader: Key,
    principal: Principal,
    authenticator: Arc<FakeCredentialAuthenticator>,
}

impl Harness {
    fn app(&self) -> &axum::Router {
        &self.nodes[0]
    }
}

fn issue(authenticator: &FakeCredentialAuthenticator, principal: Principal, fill: u8) -> Key {
    let secret = CredentialSecret::s3(&[fill; CredentialSecret::S3_BYTES]);
    let key = Key {
        id: principal.key_id.as_str().to_owned(),
        secret: secret.expose().to_owned(),
    };
    authenticator.issue(principal, secret);
    key
}

async fn harness() -> Harness {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    world.personal_drive("alice").await;
    let authenticator = Arc::new(FakeCredentialAuthenticator::default());
    let principal = world.principal("alice", CredentialScope::UNRESTRICTED);
    let alice = issue(&authenticator, principal.clone(), 7);
    let read_only = CredentialScope {
        read_only: true,
        root: None,
    };
    // Another key of alice's: the fake world derives key IDs from the subject, so rename it.
    let mut reader_principal = world.principal("alice", read_only);
    reader_principal.key_id = world.principal("alice-reader", read_only).key_id;
    let reader = issue(&authenticator, reader_principal, 8);
    let second = Services {
        keys: ContentKeys::new(world.kms.clone()),
        ..world.services.clone()
    };
    let gateway = |services: Services| {
        let settings = S3Settings {
            region: REGION.into(),
            ..S3Settings::default()
        };
        router(S3Gateway::new(
            Arc::new(TenantRouter::single(services)),
            authenticator.clone(),
            settings,
        ))
    };
    let nodes = [gateway(world.services.clone()), gateway(second)];
    Harness {
        world,
        nodes,
        alice,
        reader,
        principal,
        authenticator,
    }
}

impl Harness {
    /// Another key of alice's, rooted at `folder`.
    fn scoped_key(&self, folder: &Node) -> Key {
        let scope = CredentialScope {
            read_only: false,
            root: Some(folder.id),
        };
        let mut principal = self.world.principal("alice", scope);
        principal.key_id = self.world.principal("alice-scoped", scope).key_id;
        issue(&self.authenticator, principal, 9)
    }
}

/// Every object under the staging prefix: staged parts, and anything an upload left behind.
fn staged(world: &FakeWorld) -> Vec<String> {
    world
        .blobs
        .keys()
        .into_iter()
        .filter(|k| is_staging_key(k))
        .collect()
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

/// A request signed with AWS Signature Version 4 (header form, signed payload) whose
/// `headers` are signed too. `query` is already canonical (sorted, encoded).
fn signed(
    (method, path, query): (&str, &str, &str),
    headers: &[(&str, &str)],
    body: &[u8],
    key: &Key,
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
    let mut signed: BTreeMap<String, String> = headers
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), (*v).to_owned()))
        .collect();
    signed.insert("host".into(), HOST.into());
    signed.insert("x-amz-content-sha256".into(), payload.clone());
    signed.insert("x-amz-date".into(), stamp.clone());
    let canonical_headers = signed
        .iter()
        .map(|(k, v)| format!("{k}:{v}\n"))
        .collect::<Vec<_>>()
        .concat();
    let names = signed.keys().cloned().collect::<Vec<_>>().join(";");
    let canonical = format!("{method}\n{path}\n{query}\n{canonical_headers}\n{names}\n{payload}");
    let scope = format!("{date}/{REGION}/s3/aws4_request");
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
        hex_sha256(canonical.as_bytes())
    );
    let mut signing = format!("AWS4{}", key.secret).into_bytes();
    for part in [date.as_str(), REGION, "s3", "aws4_request"] {
        signing = hmac(&signing, part);
    }
    let signature = hex(&hmac(&signing, &to_sign));
    let uri = if query.is_empty() {
        path.to_owned()
    } else {
        format!("{path}?{query}")
    };
    let mut req = Request::builder().method(method).uri(uri);
    for (name, value) in &signed {
        req = req.header(name, value);
    }
    req.header("content-length", body.len())
        .header(
            "authorization",
            format!(
                "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={signature}",
                key.id
            ),
        )
        .body(Body::from(body.to_vec()))
        .unwrap()
}

struct Answer {
    status: StatusCode,
    etag: Option<String>,
    body: String,
}

async fn send(app: &axum::Router, req: Request<Body>) -> Answer {
    let res: Response<Body> = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let etag = res
        .headers()
        .get("etag")
        .map(|v| v.to_str().unwrap().to_owned());
    let body = res.into_body().collect().await.unwrap().to_bytes();
    Answer {
        status,
        etag,
        body: String::from_utf8_lossy(&body).into_owned(),
    }
}

async fn put(h: &Harness, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Answer {
    let req = signed(("PUT", path, ""), headers, body, &h.alice);
    send(h.app(), req).await
}

/// The text between `<tag>` and `</tag>`.
fn element<'a>(xml: &'a str, tag: &str) -> &'a str {
    let open = format!("<{tag}>");
    let start = xml.find(&open).unwrap_or_else(|| panic!("{tag} in {xml}")) + open.len();
    let end = xml[start..].find(&format!("</{tag}>")).unwrap() + start;
    &xml[start..end]
}

async fn node_named(world: &FakeWorld, name: &str) -> Option<Node> {
    let state = world.uow.state().await;
    state
        .tree
        .nodes
        .values()
        .find(|n| n.name.as_str() == name && n.trash.is_none())
        .cloned()
}

async fn content(h: &Harness, node: &Node) -> Vec<u8> {
    let s = &h.world.services;
    let file = locate(s, &h.principal.ctx, node.id, None).await.unwrap();
    let opened = open(s, &file, None).await.unwrap();
    let chunks: Vec<axum::body::Bytes> = opened.body.try_collect().await.unwrap();
    chunks.concat()
}

async fn current_blob(world: &FakeWorld, node: &Node) -> rustdrive_domain::BlobId {
    let state = world.uow.state().await;
    state.versions.versions[&node.current_version.unwrap()].blob
}

#[tokio::test]
async fn put_object_creates_the_folders_and_a_file_like_a_rest_upload() {
    let h = harness().await;
    let headers = [
        ("content-type", "text/plain"),
        ("x-amz-meta-Colour", "blue"),
        ("x-amz-tagging", "team=red&stage=draft%201"),
    ];
    let answer = put(&h, "/personal/docs/2026/a.txt", &headers, b"hello").await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let etag = answer.etag.expect("an ETag");
    assert_eq!(etag.len(), 66, "a quoted SHA-256: {etag}");

    let file = node_named(&h.world, "a.txt").await.unwrap();
    assert_eq!(file.kind, NodeKind::File);
    assert_eq!(file.mime_type.as_deref(), Some("text/plain"));
    assert_eq!(content(&h, &file).await, b"hello");
    assert!(node_named(&h.world, "2026").await.is_some());
    let created = h.world.uow.events_of(EventKind::FileCreated).await;
    assert_eq!(created.len(), 3, "docs/, 2026/ and the file");

    let s = &h.world.services;
    let tags = get_metadata(s, &h.principal.ctx, file.id, "s3.tags")
        .await
        .unwrap();
    assert_eq!(
        serde_json::Value::Object(tags.doc.as_map().clone()),
        serde_json::json!({"team": "red", "stage": "draft 1"})
    );
    let meta = get_metadata(s, &h.principal.ctx, file.id, "s3.meta")
        .await
        .unwrap();
    assert_eq!(meta.doc.as_map()["colour"], "blue");

    // Overwriting is a new version with a new ETag.
    let again = put(&h, "/personal/docs/2026/a.txt", &[], b"bye").await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    assert_ne!(again.etag.unwrap(), etag);
    assert_eq!(
        h.world.uow.events_of(EventKind::VersionCreated).await.len(),
        1
    );
}

/// Every committed event as (kind, whether audited, payload keys): what the audit chain and
/// the change feed derive their rows from.
async fn event_shapes(world: &FakeWorld) -> Vec<(EventKind, bool, Vec<String>)> {
    let state = world.uow.state().await;
    state
        .events
        .events
        .iter()
        .map(|e| (e.kind, e.audited, e.payload.keys().cloned().collect()))
        .collect()
}

#[tokio::test]
async fn put_object_commits_the_events_and_versions_of_a_rest_upload() {
    let h = harness().await;
    let rest = FakeWorld::new();
    provision_keys(&rest).await;
    let (_, root) = rest.personal_drive("alice").await;
    let before = (event_shapes(&h.world).await, event_shapes(&rest).await);
    assert_eq!(before.0, before.1, "the same seeded worlds");

    let octets = [("content-type", "application/octet-stream")];
    put(&h, "/personal/a.txt", &octets, b"one").await;
    let ctx = rest.ctx("alice");
    let first = upload_bytes(&rest, &ctx, root.id, "a.txt", b"one").await;
    put(&h, "/personal/a.txt", &octets, b"two").await;
    let target = UploadTarget::NewVersion {
        file: first.node.id,
    };
    upload_to(&rest, &ctx, target, b"two").await;

    assert_eq!(event_shapes(&h.world).await, event_shapes(&rest).await);
    let s3_file = node_named(&h.world, "a.txt").await.unwrap();
    let rest_file = node_named(&rest, "a.txt").await.unwrap();
    let versions = |state: &rustdrive_application::fakes::FakeState, file: &Node| {
        let mut numbers: Vec<_> = state
            .versions
            .versions
            .values()
            .filter(|v| v.node == file.id)
            .map(|v| (v.number, v.size, v.mime_type.clone()))
            .collect();
        numbers.sort_unstable();
        numbers
    };
    assert_eq!(
        versions(&h.world.uow.state().await, &s3_file),
        versions(&rest.uow.state().await, &rest_file)
    );
}

#[tokio::test]
async fn a_folder_marker_is_an_empty_folder() {
    let h = harness().await;
    let answer = put(&h, "/personal/empty/", &[], b"").await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let folder = node_named(&h.world, "empty").await.unwrap();
    assert_eq!(folder.kind, NodeKind::Folder);

    let answer = put(&h, "/personal/full/", &[], b"data").await;
    assert_ne!(
        answer.status,
        StatusCode::OK,
        "a folder marker has no content"
    );
}

/// Phase 7 (S12): `PutObject` counts the body in `rustdrive_upload_bytes_total{interface="s3"}`;
/// a server-side copy moves no client bytes and counts nothing.
#[tokio::test]
async fn put_object_counts_its_body_in_the_s3_upload_series() {
    let h = harness().await;
    let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
    let handle = recorder.handle();
    // `#[tokio::test]` runs on one thread, so the request body streams into this recorder.
    let _guard = metrics::set_default_local_recorder(&recorder);
    put(&h, "/personal/a.txt", &[], &[7; 1000]).await;
    let headers = [("x-amz-copy-source", "/personal/a.txt")];
    let answer = put(&h, "/personal/b.txt", &headers, b"").await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let text = handle.render();
    let line = r#"rustdrive_upload_bytes_total{interface="s3"} 1000"#;
    assert!(text.lines().any(|l| l == line), "{line} in\n{text}");
}

#[tokio::test]
async fn copy_object_reuses_the_source_blob() {
    let h = harness().await;
    put(
        &h,
        "/personal/a.txt",
        &[("x-amz-tagging", "k=v")],
        b"shared",
    )
    .await;
    let headers = [("x-amz-copy-source", "/personal/a.txt")];
    let answer = put(&h, "/personal/copies/b.txt", &headers, b"").await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert!(
        answer.body.contains("<CopyObjectResult>"),
        "{}",
        answer.body
    );

    let source = node_named(&h.world, "a.txt").await.unwrap();
    let copy = node_named(&h.world, "b.txt").await.unwrap();
    assert_eq!(
        current_blob(&h.world, &source).await,
        current_blob(&h.world, &copy).await
    );
    assert_eq!(content(&h, &copy).await, b"shared");
    let tags = get_metadata(&h.world.services, &h.principal.ctx, copy.id, "s3.tags")
        .await
        .unwrap();
    assert_eq!(
        tags.doc.as_map()["k"],
        "v",
        "COPY carries the source's tags"
    );

    let headers = [("x-amz-copy-source", "/personal/missing.txt")];
    let answer = put(&h, "/personal/c.txt", &headers, b"").await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND, "{}", answer.body);
    assert!(answer.body.contains("NoSuchKey"), "{}", answer.body);
}

#[tokio::test]
async fn delete_object_trashes_and_is_idempotent() {
    let h = harness().await;
    put(&h, "/personal/a.txt", &[], b"a").await;
    for _ in 0..2 {
        let req = signed(("DELETE", "/personal/a.txt", ""), &[], b"", &h.alice);
        let answer = send(h.app(), req).await;
        assert_eq!(answer.status, StatusCode::NO_CONTENT, "{}", answer.body);
    }
    assert!(node_named(&h.world, "a.txt").await.is_none());
    assert_eq!(h.world.uow.events_of(EventKind::FileTrashed).await.len(), 1);
}

#[tokio::test]
async fn delete_objects_reports_each_key() {
    let h = harness().await;
    put(&h, "/personal/a.txt", &[], b"a").await;
    put(&h, "/personal/b.txt", &[], b"b").await;
    let xml = "<Delete><Object><Key>a.txt</Key></Object><Object><Key>b.txt</Key></Object>\
               <Object><Key>missing.txt</Key></Object></Delete>";
    let req = signed(
        ("POST", "/personal", "delete="),
        &[],
        xml.as_bytes(),
        &h.alice,
    );
    let answer = send(h.app(), req).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(
        answer.body.matches("<Deleted>").count(),
        3,
        "{}",
        answer.body
    );
    assert!(node_named(&h.world, "a.txt").await.is_none());
    assert!(node_named(&h.world, "b.txt").await.is_none());
}

/// s3-tests `test_multi_object_delete_key_limit`: S3 takes at most 1000 keys per request, and
/// deleted none of a longer list.
#[tokio::test]
async fn delete_objects_refuses_more_than_1000_keys() {
    let h = harness().await;
    put(&h, "/personal/key-0", &[], b"a").await;
    let mut xml = String::from("<Delete>");
    for i in 0..1001 {
        xml.push_str("<Object><Key>key-");
        xml.push_str(&i.to_string());
        xml.push_str("</Key></Object>");
    }
    xml.push_str("</Delete>");
    let req = signed(
        ("POST", "/personal", "delete="),
        &[],
        xml.as_bytes(),
        &h.alice,
    );
    let answer = send(h.app(), req).await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{}", answer.body);
    assert!(answer.body.contains("MalformedXML"), "{}", answer.body);
    assert!(node_named(&h.world, "key-0").await.is_some());
}

/// s3-tests `test_multipart_copy_invalid_range`: a copy range past the source's end is
/// `InvalidRange`, not shortened to the object as a `Range` header would be.
#[tokio::test]
async fn upload_part_copy_refuses_a_range_outside_the_source() {
    let h = harness().await;
    put(&h, "/personal/source", &[], b"12345").await;
    let id = create_upload(&h, "/personal/dest").await;
    let query = format!("partNumber=1&uploadId={id}");
    for (range, status) in [
        ("bytes=0-21", StatusCode::RANGE_NOT_SATISFIABLE),
        ("bytes=3-2", StatusCode::RANGE_NOT_SATISFIABLE),
        ("bytes=0-4", StatusCode::OK),
    ] {
        let headers = [
            ("x-amz-copy-source", "/personal/source"),
            ("x-amz-copy-source-range", range),
        ];
        let req = signed(("PUT", "/personal/dest", &query), &headers, b"", &h.alice);
        let answer = send(h.app(), req).await;
        assert_eq!(answer.status, status, "{range}: {}", answer.body);
        if status != StatusCode::OK {
            assert!(answer.body.contains("InvalidRange"), "{}", answer.body);
        }
    }
}

#[tokio::test]
async fn a_read_only_key_cannot_write() {
    let h = harness().await;
    let req = signed(("PUT", "/personal/a.txt", ""), &[], b"a", &h.reader);
    let answer = send(h.app(), req).await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", answer.body);
    assert!(answer.body.contains("AccessDenied"), "{}", answer.body);
    assert!(node_named(&h.world, "a.txt").await.is_none());
}

async fn create_upload(h: &Harness, path: &str) -> String {
    let req = signed(("POST", path, "uploads="), &[], b"", &h.alice);
    let answer = send(h.app(), req).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    element(&answer.body, "UploadId").to_owned()
}

async fn upload_part(
    h: &Harness,
    node: usize,
    path: &str,
    id: &str,
    number: u16,
    data: &[u8],
) -> String {
    let query = format!("partNumber={number}&uploadId={id}");
    let req = signed(("PUT", path, &query), &[], data, &h.alice);
    let answer = send(&h.nodes[node], req).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    answer.etag.expect("a part ETag")
}

fn completion(parts: &[(u16, &str)]) -> String {
    let parts = parts
        .iter()
        .map(|(n, etag)| format!("<Part><PartNumber>{n}</PartNumber><ETag>{etag}</ETag></Part>"))
        .collect::<Vec<_>>()
        .concat();
    format!("<CompleteMultipartUpload>{parts}</CompleteMultipartUpload>")
}

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| u8::try_from(i % 251).unwrap().wrapping_add(seed))
        .collect()
}

#[tokio::test]
async fn multipart_parts_arrive_out_of_order_on_two_nodes() {
    let h = harness().await;
    let path = "/personal/big/video.bin";
    let id = create_upload(&h, path).await;
    let one = pattern(5 * MIB, 1);
    let two = pattern(1000, 2);

    let e2 = upload_part(&h, 1, path, &id, 2, &two).await;
    let earlier = upload_part(&h, 0, path, &id, 1, b"too small, and resent").await;
    let e1 = upload_part(&h, 0, path, &id, 1, &one).await;
    assert_ne!(earlier, e1);

    let query = format!("uploadId={id}");
    let req = signed(("GET", path, &query), &[], b"", &h.alice);
    let listed = send(&h.nodes[1], req).await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(listed.body.matches("<Part>").count(), 2, "{}", listed.body);

    let xml = completion(&[(1, &e1), (2, &e2)]);
    let req = signed(("POST", path, &query), &[], xml.as_bytes(), &h.alice);
    let answer = send(&h.nodes[1], req).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert!(answer.body.contains("<ETag>"), "{}", answer.body);

    let file = node_named(&h.world, "video.bin").await.unwrap();
    assert_eq!(content(&h, &file).await, [one, two].concat());
    assert!(h.world.uow.state().await.s3_multipart.uploads.is_empty());
    assert_eq!(
        staged(&h.world),
        Vec::<String>::new(),
        "the parts' objects, the resent one's included, are deleted"
    );

    let req = signed(("POST", path, &query), &[], xml.as_bytes(), &h.alice);
    let answer = send(h.app(), req).await;
    assert!(answer.body.contains("NoSuchUpload"), "{}", answer.body);
}

#[tokio::test]
async fn completion_reports_s3_part_errors() {
    let h = harness().await;
    let path = "/personal/a.bin";
    let id = create_upload(&h, path).await;
    let e1 = upload_part(&h, 0, path, &id, 1, b"small").await;
    let e2 = upload_part(&h, 1, path, &id, 2, b"last").await;
    let query = format!("uploadId={id}");
    let cases = [
        (completion(&[(1, &e1), (2, &e2)]), "EntityTooSmall"),
        (completion(&[(2, &e2), (1, &e1)]), "InvalidPartOrder"),
        (completion(&[(1, &e2)]), "InvalidPart"),
    ];
    for (xml, code) in cases {
        let req = signed(("POST", path, &query), &[], xml.as_bytes(), &h.alice);
        let answer = send(h.app(), req).await;
        assert_eq!(
            answer.status,
            StatusCode::BAD_REQUEST,
            "{code}: {}",
            answer.body
        );
        assert!(
            answer.body.contains(&format!("<Code>{code}</Code>")),
            "{}",
            answer.body
        );
    }
}

#[tokio::test]
async fn abort_leaves_nothing_behind() {
    let h = harness().await;
    let path = "/personal/gone/a.bin";
    let id = create_upload(&h, path).await;
    upload_part(&h, 0, path, &id, 1, b"one").await;
    upload_part(&h, 1, path, &id, 2, b"two").await;

    let req = signed(("GET", "/personal", "uploads="), &[], b"", &h.alice);
    let listed = send(h.app(), req).await;
    assert!(listed.body.contains(&id), "{}", listed.body);

    let query = format!("uploadId={id}");
    let req = signed(("DELETE", path, &query), &[], b"", &h.alice);
    let answer = send(&h.nodes[1], req).await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT, "{}", answer.body);

    assert!(node_named(&h.world, "a.bin").await.is_none());
    assert!(node_named(&h.world, "gone").await.is_none());
    let state = h.world.uow.state().await;
    assert!(state.versions.versions.is_empty());
    assert!(state.s3_multipart.parts.is_empty());
    drop(state);
    assert_eq!(staged(&h.world), Vec::<String>::new(), "no staged object");

    let req = signed(("DELETE", path, &query), &[], b"", &h.alice);
    let answer = send(h.app(), req).await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND, "{}", answer.body);
    assert!(answer.body.contains("NoSuchUpload"), "{}", answer.body);
}

#[tokio::test]
async fn tags_round_trip_and_rest_cannot_write_them() {
    let h = harness().await;
    put(&h, "/personal/a.txt", &[], b"a").await;
    let xml = "<Tagging><TagSet><Tag><Key>team</Key><Value>red</Value></Tag></TagSet></Tagging>";
    let req = signed(
        ("PUT", "/personal/a.txt", "tagging="),
        &[],
        xml.as_bytes(),
        &h.alice,
    );
    let answer = send(h.app(), req).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);

    let req = signed(("GET", "/personal/a.txt", "tagging="), &[], b"", &h.alice);
    let answer = send(h.app(), req).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert!(
        answer.body.contains("<Key>team</Key><Value>red</Value>"),
        "{}",
        answer.body
    );

    // REST reads them (`GET /v1/files/{id}/metadata/s3.tags`) but cannot write them.
    let file = node_named(&h.world, "a.txt").await.unwrap();
    let s = &h.world.services;
    let ctx = &h.principal.ctx;
    let tags = get_metadata(s, ctx, file.id, "s3.tags").await.unwrap();
    assert_eq!(tags.doc.as_map()["team"], "red");
    let rest = WriteMetadata {
        node: file.id,
        namespace: "s3.tags".into(),
        writer: MetadataWriter::User,
        change: Change::Replace(serde_json::json!({"team": "blue"})),
    };
    let err = write_metadata(s, ctx, rest, |_| Ok(())).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);

    let req = signed(
        ("DELETE", "/personal/a.txt", "tagging="),
        &[],
        b"",
        &h.alice,
    );
    let answer = send(h.app(), req).await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT, "{}", answer.body);
    let req = signed(("GET", "/personal/a.txt", "tagging="), &[], b"", &h.alice);
    let answer = send(h.app(), req).await;
    assert!(!answer.body.contains("<Tag>"), "{}", answer.body);

    let many = (0..11)
        .map(|i| format!("<Tag><Key>k{i}</Key><Value>v</Value></Tag>"))
        .collect::<Vec<_>>()
        .concat();
    let xml = format!("<Tagging><TagSet>{many}</TagSet></Tagging>");
    let req = signed(
        ("PUT", "/personal/a.txt", "tagging="),
        &[],
        xml.as_bytes(),
        &h.alice,
    );
    let answer = send(h.app(), req).await;
    assert!(answer.body.contains("InvalidTag"), "{}", answer.body);
}

#[tokio::test]
async fn bucket_policy_and_object_lock_are_not_implemented() {
    let h = harness().await;
    let policy = br#"{"Version":"2012-10-17","Statement":[]}"#;
    let lock = b"<ObjectLockConfiguration><ObjectLockEnabled>Enabled</ObjectLockEnabled>\
                 </ObjectLockConfiguration>";
    for (query, body) in [("policy=", &policy[..]), ("object-lock=", &lock[..])] {
        let req = signed(("PUT", "/personal", query), &[], body, &h.alice);
        let answer = send(h.app(), req).await;
        assert_eq!(
            answer.status,
            StatusCode::NOT_IMPLEMENTED,
            "{query}: {}",
            answer.body
        );
        assert!(
            answer.body.contains("<Code>NotImplemented</Code>"),
            "{}",
            answer.body
        );
    }
}

/// A canned ACL other than `private`, or an `x-amz-grant-*` header, is `501` on every write
/// that takes one, and nothing is written; `private` is accepted as a no-op.
#[tokio::test]
async fn writes_refuse_acls_other_than_private() {
    let h = harness().await;
    put(&h, "/personal/source.txt", &[], b"s").await;
    let public = ("x-amz-acl", "public-read");
    let grant = (
        "x-amz-grant-read",
        "uri=\"http://acs.amazonaws.com/groups/global/AllUsers\"",
    );
    let copy = ("x-amz-copy-source", "/personal/source.txt");
    for acl in [public, grant] {
        let answer = put(&h, "/personal/put.txt", &[acl], b"p").await;
        assert_eq!(answer.status, StatusCode::NOT_IMPLEMENTED, "put {acl:?}");
        assert!(
            answer.body.contains("<Code>NotImplemented</Code>"),
            "{}",
            answer.body
        );
        let answer = put(&h, "/personal/copy.txt", &[copy, acl], b"").await;
        assert_eq!(answer.status, StatusCode::NOT_IMPLEMENTED, "copy {acl:?}");
        let req = signed(
            ("POST", "/personal/mp.bin", "uploads="),
            &[acl],
            b"",
            &h.alice,
        );
        let answer = send(h.app(), req).await;
        assert_eq!(
            answer.status,
            StatusCode::NOT_IMPLEMENTED,
            "multipart {acl:?}"
        );
    }
    for name in ["put.txt", "copy.txt"] {
        assert!(node_named(&h.world, name).await.is_none(), "{name}");
    }
    let req = signed(("GET", "/personal", "uploads="), &[], b"", &h.alice);
    let listed = send(h.app(), req).await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert!(
        !listed.body.contains("<Upload>"),
        "no upload was recorded: {}",
        listed.body
    );

    let private = ("x-amz-acl", "private");
    let answer = put(&h, "/personal/put.txt", &[private], b"p").await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let answer = put(&h, "/personal/copy.txt", &[copy, private], b"").await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let req = signed(
        ("POST", "/personal/mp.bin", "uploads="),
        &[private],
        b"",
        &h.alice,
    );
    assert_eq!(send(h.app(), req).await.status, StatusCode::OK);
}

/// Retention R20: any `x-amz-object-lock-*` header is `501` on every write that takes one, as a
/// header or in the query of a presigned URL, and nothing is written.
#[tokio::test]
async fn writes_refuse_object_lock_headers() {
    let h = harness().await;
    put(&h, "/personal/source.txt", &[], b"s").await;
    let copy = ("x-amz-copy-source", "/personal/source.txt");
    for lock in [
        ("x-amz-object-lock-mode", "COMPLIANCE"),
        (
            "x-amz-object-lock-retain-until-date",
            "2030-01-01T00:00:00Z",
        ),
        ("x-amz-object-lock-legal-hold", "ON"),
        ("x-amz-object-lock-legal-hold", "OFF"),
        ("x-amz-object-lock-later", "1"),
    ] {
        let writes = [
            signed(("PUT", "/personal/put.txt", ""), &[lock], b"p", &h.alice),
            signed(
                ("PUT", "/personal/copy.txt", ""),
                &[copy, lock],
                b"",
                &h.alice,
            ),
            signed(
                ("POST", "/personal/mp.bin", "uploads="),
                &[lock],
                b"",
                &h.alice,
            ),
        ];
        for write in writes {
            let what = format!("{} {} {lock:?}", write.method(), write.uri());
            assert_not_implemented(&send(h.app(), write).await, &what);
        }
    }
    let query = "x-amz-object-lock-mode=COMPLIANCE";
    let presigned = signed(("PUT", "/personal/put.txt", query), &[], b"p", &h.alice);
    assert_not_implemented(&send(h.app(), presigned).await, query);

    for name in ["put.txt", "copy.txt"] {
        assert!(node_named(&h.world, name).await.is_none(), "{name}");
    }
    let req = signed(("GET", "/personal", "uploads="), &[], b"", &h.alice);
    let listed = send(h.app(), req).await;
    assert!(!listed.body.contains("<Upload>"), "{}", listed.body);
    let created = h.world.uow.events_of(EventKind::FileCreated).await;
    assert_eq!(created.len(), 1, "only the source");
}

fn assert_not_implemented(answer: &Answer, what: &str) {
    assert_eq!(answer.status, StatusCode::NOT_IMPLEMENTED, "{what}");
    let code = element(&answer.body, "Code");
    assert_eq!(code, "NotImplemented", "{what}");
}

/// Retention R20: deleting one version, or past a governance lock, is `501` and trashes
/// nothing; `versionId=null` names the object and works.
#[tokio::test]
async fn deletes_refuse_a_version_and_the_governance_bypass() {
    let h = harness().await;
    put(&h, "/personal/a.txt", &[], b"a").await;
    let path = "/personal/a.txt";
    let bypass = |value| ("x-amz-bypass-governance-retention", value);
    let id = node_named(&h.world, "a.txt").await.unwrap().id.to_string();
    for (query, headers) in [
        (format!("versionId={id}"), vec![]),
        ("versionId=".into(), vec![]),
        (String::new(), vec![bypass("true")]),
        (String::new(), vec![bypass("false")]),
        ("versionId=null".into(), vec![bypass("true")]),
        ("x-amz-bypass-governance-retention=true".into(), vec![]),
    ] {
        let req = signed(("DELETE", path, &query), &headers, b"", &h.alice);
        let what = format!("{query} {headers:?}");
        assert_not_implemented(&send(h.app(), req).await, &what);
    }
    assert!(node_named(&h.world, "a.txt").await.is_some());
    assert_eq!(h.world.uow.events_of(EventKind::FileTrashed).await.len(), 0);

    let req = signed(("DELETE", path, "versionId=null"), &[], b"", &h.alice);
    let answer = send(h.app(), req).await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT, "{}", answer.body);
    assert!(node_named(&h.world, "a.txt").await.is_none());
}

#[tokio::test]
async fn delete_objects_refuses_versions_per_key_and_the_bypass_as_a_whole() {
    let h = harness().await;
    for name in ["plain", "null", "version"] {
        put(&h, &format!("/personal/{name}"), &[], b"x").await;
    }
    let xml = "<Delete><Object><Key>version</Key><VersionId>v1</VersionId></Object>\
               <Object><Key>null</Key><VersionId>null</VersionId></Object>\
               <Object><Key>plain</Key></Object></Delete>";
    let request = |headers: &[(&str, &str)]| {
        let target = ("POST", "/personal", "delete=");
        signed(target, headers, xml.as_bytes(), &h.alice)
    };
    let bypass = [("x-amz-bypass-governance-retention", "true")];
    assert_not_implemented(&send(h.app(), request(&bypass)).await, "bypass");
    assert_eq!(h.world.uow.events_of(EventKind::FileTrashed).await.len(), 0);

    let answer = send(h.app(), request(&[])).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(answer.body.matches("<Deleted>").count(), 2);
    let error = element(&answer.body, "Error");
    assert_eq!(element(error, "Key"), "version");
    assert_eq!(element(error, "VersionId"), "v1");
    assert_eq!(element(error, "Code"), "NotImplemented");
    assert!(node_named(&h.world, "version").await.is_some());
    for name in ["plain", "null"] {
        assert!(node_named(&h.world, name).await.is_none(), "{name}");
    }
}

/// Retention R8: deleting a held object trashes it as any other, and says nothing of the hold.
#[tokio::test]
async fn deleting_a_held_object_trashes_it_with_its_versions() {
    let h = harness().await;
    for (name, delete_all) in [("one.txt", false), ("many.txt", true)] {
        let path = format!("/personal/{name}");
        put(&h, &path, &[], b"first").await;
        put(&h, &path, &[], b"second").await;
        let file = node_named(&h.world, name).await.unwrap();
        let hold = PlaceHold {
            name: "Case 7".into(),
            reason: "litigation".into(),
            targets: vec![HoldOn::Node(file.id)],
        };
        let counsel = h.world.admin_ctx("counsel");
        place_hold(&h.world.services, &counsel, hold).await.unwrap();

        let (status, req) = if delete_all {
            let xml = format!("<Delete><Object><Key>{name}</Key></Object></Delete>");
            let target = ("POST", "/personal", "delete=");
            let req = signed(target, &[], xml.as_bytes(), &h.alice);
            (StatusCode::OK, req)
        } else {
            let req = signed(("DELETE", &path, ""), &[], b"", &h.alice);
            (StatusCode::NO_CONTENT, req)
        };
        let answer = send(h.app(), req).await;
        assert_eq!(answer.status, status, "{}", answer.body);
        assert!(!answer.body.contains("<Error>"), "{}", answer.body);

        let state = h.world.uow.state().await;
        assert!(state.tree.nodes[&file.id].is_trashed());
        let versions = state.versions.versions.values();
        assert_eq!(versions.filter(|v| v.node == file.id).count(), 2);
    }
}

#[tokio::test]
async fn copy_object_refuses_what_it_does_not_do() {
    let h = harness().await;
    put(
        &h,
        "/personal/a.txt",
        &[("content-type", "text/plain")],
        b"a",
    )
    .await;
    let cases: [&[(&str, &str)]; 3] = [
        &[("x-amz-copy-source", "/personal/a.txt?versionId=v1")],
        &[
            ("x-amz-copy-source", "/personal/a.txt"),
            ("x-amz-copy-source-if-match", "\"etag\""),
        ],
        &[
            ("x-amz-copy-source", "/personal/a.txt"),
            (
                "x-amz-copy-source-if-modified-since",
                "Wed, 21 Oct 2015 07:28:00 GMT",
            ),
        ],
    ];
    for headers in cases {
        let answer = put(&h, "/personal/b.txt", headers, b"").await;
        assert_eq!(
            answer.status,
            StatusCode::NOT_IMPLEMENTED,
            "{headers:?}: {}",
            answer.body
        );
    }
    assert!(node_named(&h.world, "b.txt").await.is_none());

    let onto_itself = [("x-amz-copy-source", "/personal/a.txt")];
    let answer = put(&h, "/personal/a.txt", &onto_itself, b"").await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{}", answer.body);
    assert!(answer.body.contains("InvalidRequest"), "{}", answer.body);

    let replace = [
        ("x-amz-copy-source", "/personal/a.txt"),
        ("x-amz-metadata-directive", "REPLACE"),
        ("content-type", "text/csv"),
        ("x-amz-meta-kind", "table"),
    ];
    let answer = put(&h, "/personal/a.txt", &replace, b"").await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let file = node_named(&h.world, "a.txt").await.unwrap();
    assert_eq!(file.mime_type.as_deref(), Some("text/csv"));
    let meta = get_metadata(&h.world.services, &h.principal.ctx, file.id, "s3.meta")
        .await
        .unwrap();
    assert_eq!(meta.doc.as_map()["kind"], "table");

    let copy = [
        ("x-amz-copy-source", "/personal/a.txt"),
        ("content-type", "image/png"),
    ];
    let answer = put(&h, "/personal/c.txt", &copy, b"").await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let copied = node_named(&h.world, "c.txt").await.unwrap();
    assert_eq!(
        copied.mime_type.as_deref(),
        Some("text/csv"),
        "COPY keeps the source's type"
    );
}

#[tokio::test]
async fn a_folder_key_neither_deletes_nor_reveals_objects_outside_its_folder() {
    let h = harness().await;
    put(&h, "/personal/a.txt", &[], b"a").await;
    put(&h, "/personal/f/b.txt", &[], b"b").await;
    let folder = node_named(&h.world, "f").await.unwrap();
    let scoped = h.scoped_key(&folder);

    for path in ["/personal/a.txt", "/personal/missing.txt"] {
        let req = signed(("DELETE", path, ""), &[], b"", &scoped);
        let answer = send(h.app(), req).await;
        assert_eq!(
            answer.status,
            StatusCode::NO_CONTENT,
            "{path}: {}",
            answer.body
        );
    }
    let xml = "<Delete><Object><Key>a.txt</Key></Object></Delete>";
    let req = signed(
        ("POST", "/personal", "delete="),
        &[],
        xml.as_bytes(),
        &scoped,
    );
    let answer = send(h.app(), req).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert!(answer.body.contains("<Deleted>"), "{}", answer.body);
    assert!(!answer.body.contains("<Error>"), "{}", answer.body);
    assert!(
        node_named(&h.world, "a.txt").await.is_some(),
        "nothing was trashed"
    );

    // An upload alice started with another key, outside the folder.
    let path = "/personal/a.txt";
    let id = create_upload(&h, path).await;
    let req = signed(("GET", "/personal", "uploads="), &[], b"", &scoped);
    let listed = send(h.app(), req).await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert!(!listed.body.contains(&id), "{}", listed.body);
    let query = format!("uploadId={id}");
    for method in ["GET", "DELETE"] {
        let req = signed((method, path, &query), &[], b"", &scoped);
        let answer = send(h.app(), req).await;
        assert_eq!(
            answer.status,
            StatusCode::NOT_FOUND,
            "{method}: {}",
            answer.body
        );
        assert!(answer.body.contains("NoSuchUpload"), "{}", answer.body);
    }
    assert_eq!(h.world.uow.state().await.s3_multipart.uploads.len(), 1);

    let req = signed(("DELETE", "/personal/f/b.txt", ""), &[], b"", &scoped);
    let answer = send(h.app(), req).await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT, "{}", answer.body);
    assert!(
        node_named(&h.world, "b.txt").await.is_none(),
        "inside, it deletes"
    );
}

// ---------------------------------------------------------------------------------------------
// Storage quotas (quotas task 4.6): `403 QuotaExceeded`, after authorization.

/// Limits alice's tenant to `bytes`, its counters reconciled.
async fn limit_tenant(h: &Harness, bytes: u64) {
    use rustdrive_application::ports::Clock as _;
    let (tenant, now) = (h.world.tenant(), h.world.clock.now());
    let state = h.world.uow.shared_state();
    state
        .lock()
        .await
        .usage
        .limit_tenant(tenant, Some(bytes), now);
}

/// Caps alice at `bytes` in a tenant with ample room.
async fn cap_alice(h: &Harness, bytes: u64) {
    limit_tenant(h, 1 << 40).await;
    let key = (h.world.tenant(), rustdrive_domain::SubjectId::new("alice"));
    let state = h.world.uow.shared_state();
    state.lock().await.usage.users.entry(key).or_default().cap = Some(bytes);
}

fn assert_quota_exceeded(answer: &Answer, scope: &str) {
    assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", answer.body);
    assert!(
        answer.body.contains("<Code>QuotaExceeded</Code>"),
        "{}",
        answer.body
    );
    assert!(answer.body.contains(scope), "{scope}: {}", answer.body);
}

#[tokio::test]
async fn put_object_past_the_limit_or_the_cap_is_quota_exceeded() {
    let h = harness().await;
    limit_tenant(&h, 3).await;
    let answer = put(&h, "/personal/a.txt", &[], b"hello").await;
    assert_quota_exceeded(&answer, "the organization");
    assert!(node_named(&h.world, "a.txt").await.is_none());
    assert!(h.world.uow.state().await.versions.versions.is_empty());

    let h = harness().await;
    cap_alice(&h, 3).await;
    let answer = put(&h, "/personal/a.txt", &[], b"hello").await;
    assert_quota_exceeded(&answer, "your storage cap");
    assert!(node_named(&h.world, "a.txt").await.is_none());
    let answer = put(&h, "/personal/b.txt", &[], b"abc").await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
}

#[tokio::test]
async fn a_read_only_key_in_a_full_tenant_is_access_denied_not_quota_exceeded() {
    let h = harness().await;
    limit_tenant(&h, 0).await;
    let req = signed(("PUT", "/personal/a.txt", ""), &[], b"a", &h.reader);
    let answer = send(h.app(), req).await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", answer.body);
    assert!(answer.body.contains("AccessDenied"), "{}", answer.body);
    assert!(!answer.body.contains("QuotaExceeded"), "{}", answer.body);
}

#[tokio::test]
async fn copy_object_past_the_limit_is_quota_exceeded_and_reads_and_deletes_still_work() {
    let h = harness().await;
    put(&h, "/personal/a.txt", &[], b"12345").await;
    limit_tenant(&h, 7).await;
    let headers = [("x-amz-copy-source", "/personal/a.txt")];
    let answer = put(&h, "/personal/b.txt", &headers, b"").await;
    assert_quota_exceeded(&answer, "the organization");
    assert!(node_named(&h.world, "b.txt").await.is_none());

    let req = signed(("GET", "/personal/a.txt", ""), &[], b"", &h.alice);
    let read = send(h.app(), req).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    let req = signed(("DELETE", "/personal/a.txt", ""), &[], b"", &h.alice);
    let deleted = send(h.app(), req).await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
}

#[tokio::test]
async fn parts_are_fast_checked_and_a_refused_completion_keeps_them() {
    let h = harness().await;
    put(&h, "/personal/source", &[], b"12345").await;
    // 5 bytes stored, 8 free.
    limit_tenant(&h, 13).await;
    let path = "/personal/dest";
    let id = create_upload(&h, path).await;
    let e1 = upload_part(&h, 0, path, &id, 1, b"666666").await;

    // A second part would take the staged parts past the free bytes.
    let query = format!("partNumber=2&uploadId={id}");
    let req = signed(("PUT", path, &query), &[], b"666666", &h.alice);
    assert_quota_exceeded(&send(h.app(), req).await, "the organization");
    // Resending part 1 replaces it, so only its new length counts.
    let e1 = {
        let resent = upload_part(&h, 1, path, &id, 1, b"777777").await;
        assert_ne!(resent, e1);
        resent
    };
    // UploadPartCopy is checked by the copied length.
    let whole = [("x-amz-copy-source", "/personal/source")];
    let req = signed(("PUT", path, &query), &whole, b"", &h.alice);
    assert_quota_exceeded(&send(h.app(), req).await, "the organization");
    let two_bytes = [
        ("x-amz-copy-source", "/personal/source"),
        ("x-amz-copy-source-range", "bytes=0-1"),
    ];
    let req = signed(("PUT", path, &query), &two_bytes, b"", &h.alice);
    let copied = send(h.app(), req).await;
    assert_eq!(copied.status, StatusCode::OK, "{}", copied.body);
    assert_eq!(h.world.uow.state().await.s3_multipart.parts.len(), 2);

    // The limit drops: the completion is refused with a plain 403 and keeps every part.
    limit_tenant(&h, 7).await;
    let xml = completion(&[(1, &e1)]);
    let query = format!("uploadId={id}");
    let req = signed(("POST", path, &query), &[], xml.as_bytes(), &h.alice);
    assert_quota_exceeded(&send(h.app(), req).await, "the organization");
    assert!(node_named(&h.world, "dest").await.is_none());
    let req = signed(("GET", path, &query), &[], b"", &h.alice);
    let listed = send(h.app(), req).await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(listed.body.matches("<Part>").count(), 2, "{}", listed.body);

    // Aborting at the limit still works.
    let req = signed(("DELETE", path, &query), &[], b"", &h.alice);
    let aborted = send(h.app(), req).await;
    assert_eq!(aborted.status, StatusCode::NO_CONTENT, "{}", aborted.body);
}
