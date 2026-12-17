//! `/v1/files` and `/v1/trash` over the in-memory fakes (tasks 6.1-6.5, and the 5.1 API test
//! that a retried create makes one folder).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{BlobCalls, FakeAuthenticator, FakeWorld};
use rustdrive_application::ports::{Clock, IdGen};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_domain::{
    Blob, BlobId, BlobState, Cipher, DepthLimit, DriveRole, EventKind, KekVersion, NewNode, Node,
    NodeId, NodeKind, NodeName, SubjectId, Version, VersionId,
};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const BOB: &str = "bob-token";
const OLGA: &str = "olga-token";

struct Api {
    world: FakeWorld,
    app: axum::Router,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

impl Reply {
    fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or_default()
    }

    fn etag(&self) -> String {
        self.headers["etag"].to_str().unwrap().to_owned()
    }

    fn id(&self) -> String {
        self.body["id"].as_str().unwrap().to_owned()
    }
}

fn api() -> Api {
    api_with(DepthLimit::DEFAULT)
}

fn api_with(max_depth: DepthLimit) -> Api {
    let mut world = FakeWorld::new();
    world.services.settings.max_depth = max_depth;
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, world.ctx("alice"));
    auth.insert(BOB, world.ctx("bob"));
    auth.insert(OLGA, world.ctx("olga"));
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    Api {
        world,
        app: router(health, state),
    }
}

impl Api {
    async fn send(&self, req: Request<Body>) -> Reply {
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        Reply {
            status,
            headers,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        }
    }

    async fn call(&self, method: Method, path: &str, token: &str, body: Option<Value>) -> Reply {
        self.call_with(method, path, token, body, &[]).await
    }

    async fn call_with(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
        headers: &[(&str, &str)],
    ) -> Reply {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {token}"));
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let req = match body {
            Some(b) => builder
                .header("content-type", "application/json")
                .body(Body::from(b.to_string())),
            None => builder.body(Body::empty()),
        };
        self.send(req.unwrap()).await
    }

    async fn create(&self, token: &str, parent: &str, name: &str) -> Reply {
        let body = json!({"kind": "folder", "parentId": parent, "name": name});
        self.call(Method::POST, "/v1/files", token, Some(body))
            .await
    }

    async fn folder(&self, token: &str, parent: &str, name: &str) -> String {
        let reply = self.create(token, parent, name).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        reply.id()
    }

    async fn patch(&self, token: &str, id: &str, body: Value) -> Reply {
        let path = format!("/v1/files/{id}");
        self.call(Method::PATCH, &path, token, Some(body)).await
    }

    async fn post(&self, token: &str, path: &str) -> Reply {
        self.call(Method::POST, path, token, None).await
    }

    async fn get(&self, token: &str, path: &str) -> Reply {
        self.call(Method::GET, path, token, None).await
    }

    /// Alice's personal drive and root folder IDs.
    async fn home(&self) -> (String, String) {
        let (drive, root) = self.world.personal_drive("alice").await;
        (drive.id.to_string(), root.id.to_string())
    }

    /// A chain of `levels` folders below `parent`; returns the deepest.
    async fn chain(&self, parent: &str, levels: usize) -> String {
        let mut current = parent.to_owned();
        for i in 0..levels {
            current = self.folder(ALICE, &current, &format!("l{i}")).await;
        }
        current
    }

    /// Seeds a file of `size` bytes in `parent` with one version and a blob with one reference.
    async fn file(&self, parent: &str, name: &str, size: u64) -> (String, BlobId) {
        let w = &self.world;
        let parent = NodeId::from_uuid(parent.parse().unwrap());
        let mut tx = rustdrive_application::UnitOfWork::begin(&*w.uow)
            .await
            .unwrap();
        let parent = tx.tree().get(w.tenant(), parent).await.unwrap().unwrap();
        let now = w.clock.now();
        let blob = Blob {
            id: BlobId::from_uuid(w.ids.next()),
            tenant: w.tenant(),
            locator: None,
            object_key: format!("objects/{name}"),
            size,
            refcount: 1,
            wrapped_dek: Some(vec![1; 40]),
            kek_version: KekVersion::FIRST,
            cipher: Cipher::default(),
            segment_size: 65_536,
            confidential: false,
            state: BlobState::Active,
            created_at: now,
        };
        let new = NewNode {
            id: NodeId::from_uuid(w.ids.next()),
            kind: NodeKind::File,
            name: NodeName::parse(name).unwrap(),
            created_by: SubjectId::new("alice"),
            at: now,
        };
        let mut node = Node::child_of(&parent, new, DepthLimit::DEFAULT).unwrap();
        let version = Version {
            id: VersionId::from_uuid(w.ids.next()),
            tenant: w.tenant(),
            node: node.id,
            number: 1,
            blob: blob.id,
            size,
            mime_type: "application/octet-stream".into(),
            label: None,
            keep_forever: false,
            created_by: SubjectId::new("alice"),
            created_at: now,
        };
        node.size = size;
        node.current_version = Some(version.id);
        tx.blobs().insert_or_get(&blob).await.unwrap();
        tx.tree().insert(&node).await.unwrap();
        tx.versions().insert(&version).await.unwrap();
        tx.commit().await.unwrap();
        (node.id.to_string(), blob.id)
    }

    async fn refcount(&self, blob: BlobId) -> u64 {
        self.world.uow.state().await.blobs.blobs[&blob].refcount
    }

    async fn folders_named(&self, name: &str) -> usize {
        let state = self.world.uow.state().await;
        state
            .tree
            .nodes
            .values()
            .filter(|n| n.name.as_str() == name)
            .count()
    }
}

#[tokio::test]
async fn creating_a_folder_returns_it_with_an_etag_and_records_one_event() {
    let api = api();
    let (drive, root) = api.home().await;

    let reply = api.create(ALICE, &root, "Reports").await;

    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    assert_eq!(reply.body["kind"], "folder");
    assert_eq!(reply.body["name"], "Reports");
    assert_eq!(reply.body["parentId"], root);
    assert_eq!(reply.body["driveId"], drive);
    assert_eq!(reply.body["etag"], reply.etag());
    let events = api.world.uow.events_of(EventKind::FileCreated).await;
    assert_eq!(events.len(), 1);
}

#[tokio::test]
async fn a_retried_create_with_the_same_idempotency_key_makes_one_folder() {
    let api = api();
    let (_, root) = api.home().await;
    let body = json!({"kind": "folder", "parentId": root, "name": "Reports"});
    let send = || {
        api.call_with(
            Method::POST,
            "/v1/files",
            ALICE,
            Some(body.clone()),
            &[("idempotency-key", "create-reports-1")],
        )
    };

    let first = send().await;
    let retry = send().await;

    assert_eq!(first.status, StatusCode::CREATED, "{}", first.body);
    assert_eq!(retry.status, StatusCode::CREATED, "{}", retry.body);
    assert_eq!(retry.body, first.body);
    assert_eq!(retry.etag(), first.etag());
    assert_eq!(retry.headers["idempotent-replayed"], "true");
    assert_eq!(api.folders_named("Reports").await, 1);
    let events = api.world.uow.events_of(EventKind::FileCreated).await;
    assert_eq!(events.len(), 1);

    let again = api.create(ALICE, &root, "Reports").await;
    assert_eq!(
        (again.status, again.code()),
        (StatusCode::CONFLICT, "name_conflict"),
        "without the key it is a second create"
    );
}

#[tokio::test]
async fn creating_without_access_is_404_and_creates_nothing() {
    let api = api();
    let (_, root) = api.home().await;

    let reply = api.create(BOB, &root, "x").await;

    assert_eq!(
        (reply.status, reply.code()),
        (StatusCode::NOT_FOUND, "not_found")
    );
    assert_eq!(api.folders_named("x").await, 0);
}

#[tokio::test]
async fn creating_past_the_nesting_limit_is_422() {
    let api = api();
    let (_, root) = api.home().await;
    let deepest = api.chain(&root, 14).await;

    let reply = api.create(ALICE, &deepest, "x").await;

    assert_eq!(
        (reply.status, reply.code()),
        (StatusCode::UNPROCESSABLE_ENTITY, "depth_limit")
    );
    assert_eq!(reply.headers["content-type"], "application/problem+json");
    assert!(reply.body["detail"].as_str().unwrap().contains("14"));
    assert_eq!(api.folders_named("x").await, 0);
}

#[tokio::test]
async fn shortcuts_point_at_their_target_and_need_one() {
    let api = api();
    let (_, root) = api.home().await;
    let target = api.folder(ALICE, &root, "target").await;

    let body = json!({"kind": "shortcut", "parentId": root, "name": "link",
                      "shortcutTargetId": target, "description": "see"});
    let reply = api.call(Method::POST, "/v1/files", ALICE, Some(body)).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    let got = api.get(ALICE, &format!("/v1/files/{}", reply.id())).await;
    assert_eq!(got.body["kind"], "shortcut");
    assert_eq!(got.body["shortcutTargetId"], target);
    assert_eq!(got.body["description"], "see");

    let body = json!({"kind": "shortcut", "parentId": root, "name": "broken"});
    let reply = api.call(Method::POST, "/v1/files", ALICE, Some(body)).await;
    assert_eq!(
        (reply.status, reply.code()),
        (StatusCode::BAD_REQUEST, "invalid_request")
    );
}

#[tokio::test]
async fn get_honors_fields_and_if_none_match() {
    let api = api();
    let (_, root) = api.home().await;
    let id = api.folder(ALICE, &root, "a").await;
    let path = format!("/v1/files/{id}");

    let full = api.get(ALICE, &path).await;
    assert_eq!(full.status, StatusCode::OK);
    let partial = api.get(ALICE, &format!("{path}?fields=id,name")).await;
    assert_eq!(partial.body, json!({"id": id, "name": "a"}));

    let etag = full.etag();
    let cached = api
        .call_with(Method::GET, &path, ALICE, None, &[("if-none-match", &etag)])
        .await;
    assert_eq!(cached.status, StatusCode::NOT_MODIFIED);
    let other = api.get(BOB, &path).await;
    assert_eq!(other.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn listing_pages_with_signed_tokens_bound_to_the_query() {
    let api = api();
    let (_, root) = api.home().await;
    for name in ["d.txt", "Beta", "c.txt", "Alpha"] {
        api.folder(ALICE, &root, name).await;
    }
    let other = api.folder(ALICE, &root, "zz").await;
    let listing = |query: &str| format!("/v1/files?parentId={root}{query}");

    let first = api.get(ALICE, &listing("&pageSize=2&fields=name")).await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    assert_eq!(
        first.body["files"],
        json!([{"name": "Alpha"}, {"name": "Beta"}])
    );
    let token = first.body["nextPageToken"].as_str().unwrap().to_owned();

    let second = api
        .get(
            ALICE,
            &listing(&format!("&pageSize=2&fields=name&pageToken={token}")),
        )
        .await;
    assert_eq!(
        second.body["files"],
        json!([{"name": "c.txt"}, {"name": "d.txt"}])
    );
    let token2 = second.body["nextPageToken"].as_str().unwrap().to_owned();
    let last = api
        .get(
            ALICE,
            &listing(&format!("&pageSize=2&fields=name&pageToken={token2}")),
        )
        .await;
    assert_eq!(last.body["files"], json!([{"name": "zz"}]));
    assert!(last.body.get("nextPageToken").is_none());

    let mut tampered = token.clone();
    tampered.replace_range(0..1, if token.starts_with('0') { "1" } else { "0" });
    let reply = api
        .get(
            ALICE,
            &listing(&format!("&pageSize=2&pageToken={tampered}")),
        )
        .await;
    assert_eq!(
        (reply.status, reply.code()),
        (StatusCode::BAD_REQUEST, "invalid_request")
    );
    let reply = api
        .get(
            ALICE,
            &listing(&format!("&pageSize=2&orderBy=size&pageToken={token}")),
        )
        .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "bound to the order");
    let path = format!("/v1/files?parentId={other}&pageToken={token}");
    assert_eq!(api.get(ALICE, &path).await.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn listing_hides_trashed_children_unless_asked() {
    let api = api();
    let (_, root) = api.home().await;
    let a = api.folder(ALICE, &root, "a").await;
    api.folder(ALICE, &root, "b").await;
    api.post(ALICE, &format!("/v1/files/{a}/trash")).await;

    let live = api.get(ALICE, &format!("/v1/files?parentId={root}")).await;
    let trashed = api
        .get(ALICE, &format!("/v1/files?parentId={root}&trashed=true"))
        .await;

    assert_eq!(live.body["files"].as_array().unwrap().len(), 1);
    assert_eq!(trashed.body["files"][0]["name"], "a");
    assert_eq!(trashed.body["files"][0]["trashed"], true);
}

#[tokio::test]
async fn patch_renames_under_if_match() {
    let api = api();
    let (_, root) = api.home().await;
    let created = api.create(ALICE, &root, "a").await;
    let id = created.id();
    let path = format!("/v1/files/{id}");

    let renamed = api
        .call_with(
            Method::PATCH,
            &path,
            ALICE,
            Some(json!({"name": "b"})),
            &[("if-match", &created.etag())],
        )
        .await;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    assert_eq!(renamed.body["name"], "b");
    assert_ne!(renamed.etag(), created.etag());

    let stale = api
        .call_with(
            Method::PATCH,
            &path,
            ALICE,
            Some(json!({"name": "c"})),
            &[("if-match", &created.etag())],
        )
        .await;
    assert_eq!(
        (stale.status, stale.code()),
        (StatusCode::PRECONDITION_FAILED, "precondition_failed")
    );
    assert_eq!(api.get(ALICE, &path).await.body["name"], "b");
    assert_eq!(
        api.world.uow.events_of(EventKind::FileRenamed).await.len(),
        1
    );
}

#[tokio::test]
async fn patch_name_conflict_and_cycle_are_409() {
    let api = api();
    let (_, root) = api.home().await;
    let a = api.folder(ALICE, &root, "A").await;
    api.folder(ALICE, &root, "B").await;
    let child = api.folder(ALICE, &a, "child").await;

    let reply = api.patch(ALICE, &a, json!({"name": "B"})).await;
    assert_eq!(
        (reply.status, reply.code()),
        (StatusCode::CONFLICT, "name_conflict")
    );
    let reply = api.patch(ALICE, &a, json!({"parentId": child})).await;
    assert_eq!(
        (reply.status, reply.code()),
        (StatusCode::CONFLICT, "cycle")
    );
}

#[tokio::test]
async fn moving_a_subtree_past_the_limit_is_422_and_moves_nothing() {
    let api = api();
    let (_, root) = api.home().await;
    // A folder whose subtree is 5 levels deep, moved into a folder 10 levels below the root.
    let tall = api.folder(ALICE, &root, "tall").await;
    api.chain(&tall, 5).await;
    let ten = api.chain(&root, 10).await;

    let reply = api.patch(ALICE, &tall, json!({"parentId": ten})).await;

    assert_eq!(
        (reply.status, reply.code()),
        (StatusCode::UNPROCESSABLE_ENTITY, "depth_limit")
    );
    let got = api.get(ALICE, &format!("/v1/files/{tall}")).await;
    assert_eq!(got.body["parentId"], root);
}

#[tokio::test]
async fn a_move_keeps_ids_and_records_one_event() {
    let api = api();
    let (_, root) = api.home().await;
    let a = api.folder(ALICE, &root, "A").await;
    let child = api.folder(ALICE, &a, "child").await;
    let b = api.folder(ALICE, &root, "B").await;

    let reply = api.patch(ALICE, &a, json!({"parentId": b})).await;

    assert_eq!((reply.status, reply.id()), (StatusCode::OK, a.clone()));
    let listed = api.get(ALICE, &format!("/v1/files?parentId={a}")).await;
    assert_eq!(listed.body["files"][0]["id"], child);
    assert_eq!(api.world.uow.events_of(EventKind::FileMoved).await.len(), 1);
}

#[tokio::test]
async fn stars_are_private_to_each_user() {
    let api = api();
    let (drive, root) = api.world.shared_drive("Team", "alice").await;
    api.world
        .add_member(drive.id, "bob", DriveRole::Member)
        .await;
    let doc = api.folder(ALICE, &root.id.to_string(), "doc").await;

    let starred = api.patch(ALICE, &doc, json!({"starred": true})).await;
    assert_eq!(starred.body["starred"], true);

    let path = format!("/v1/files/{doc}");
    assert_eq!(api.get(ALICE, &path).await.body["starred"], true);
    assert_eq!(api.get(BOB, &path).await.body["starred"], false);
}

#[tokio::test]
async fn copying_a_2_gib_file_writes_no_bytes_and_adds_a_reference() {
    let api = api();
    let (_, root) = api.home().await;
    let dest = api.folder(ALICE, &root, "dest").await;
    let (big, blob) = api.file(&root, "big.iso", 2 * 1024 * 1024 * 1024).await;

    let reply = api
        .call(
            Method::POST,
            &format!("/v1/files/{big}/copy"),
            ALICE,
            Some(json!({"parentId": dest})),
        )
        .await;

    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    assert_eq!(reply.body["size"], 2u64 * 1024 * 1024 * 1024);
    assert_ne!(reply.body["currentVersionId"], Value::Null);
    assert_eq!(api.world.blobs.calls(), BlobCalls::default());
    assert_eq!(api.refcount(blob).await, 2);
}

#[tokio::test]
async fn copying_a_subtree_past_the_limit_is_422() {
    let api = api_with(DepthLimit::new(3));
    let (_, root) = api.home().await;
    let src = api.folder(ALICE, &root, "src").await;
    api.chain(&src, 1).await;
    let two = api.chain(&root, 2).await;

    let path = format!("/v1/files/{src}/copy");
    let reply = api
        .call(Method::POST, &path, ALICE, Some(json!({"parentId": two})))
        .await;

    assert_eq!(
        (reply.status, reply.code()),
        (StatusCode::UNPROCESSABLE_ENTITY, "depth_limit")
    );
    assert_eq!(api.folders_named("src").await, 1);
}

#[tokio::test]
async fn trash_list_and_restore_with_a_suffix() {
    let api = api();
    let (drive, root) = api.home().await;
    let report = api.folder(ALICE, &root, "Report").await;

    let trashed = api.post(ALICE, &format!("/v1/files/{report}/trash")).await;
    assert_eq!(trashed.status, StatusCode::OK, "{}", trashed.body);
    assert_eq!(trashed.body["trashed"], true);
    assert!(trashed.body["trashedAt"].is_string());
    api.folder(ALICE, &root, "Report").await;

    let listed = api.get(ALICE, &format!("/v1/trash?driveId={drive}")).await;
    assert_eq!(listed.body["files"][0]["id"], report);

    let restored = api
        .post(ALICE, &format!("/v1/files/{report}/restore"))
        .await;
    assert_eq!(restored.status, StatusCode::OK, "{}", restored.body);
    assert_eq!(restored.body["name"], "Report (1)");
    assert_eq!(restored.body["parentId"], root);
    assert_eq!(restored.body["trashed"], false);

    let again = api
        .post(ALICE, &format!("/v1/files/{report}/restore"))
        .await;
    assert_eq!(
        (again.status, again.code()),
        (StatusCode::CONFLICT, "conflict")
    );
}

#[tokio::test]
async fn the_trash_listing_pages_with_signed_tokens() {
    let api = api();
    let (drive, root) = api.home().await;
    for name in ["a", "b", "c"] {
        let id = api.folder(ALICE, &root, name).await;
        api.post(ALICE, &format!("/v1/files/{id}/trash")).await;
    }
    let path = format!("/v1/trash?driveId={drive}&pageSize=2");

    let first = api.get(ALICE, &path).await;
    let token = first.body["nextPageToken"].as_str().unwrap().to_owned();
    let rest = api.get(ALICE, &format!("{path}&pageToken={token}")).await;

    assert_eq!(first.body["files"].as_array().unwrap().len(), 2);
    assert_eq!(rest.body["files"].as_array().unwrap().len(), 1);
    let other = api.get(BOB, &format!("/v1/trash?driveId={drive}")).await;
    assert_eq!(other.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn permanent_delete_and_empty_trash_need_an_organizer() {
    let api = api();
    let (drive, root) = api.world.shared_drive("Team", "olga").await;
    api.world
        .add_member(drive.id, "bob", DriveRole::Member)
        .await;
    let root = root.id.to_string();
    let doc = api.folder(BOB, &root, "doc").await;
    let path = format!("/v1/files/{doc}");

    let reply = api.call(Method::DELETE, &path, BOB, None).await;
    assert_eq!(
        (reply.status, reply.code()),
        (StatusCode::FORBIDDEN, "forbidden")
    );
    assert_eq!(
        api.get(BOB, &path).await.status,
        StatusCode::OK,
        "the file stays"
    );

    api.post(BOB, &format!("{path}/trash")).await;
    let trash = format!("/v1/trash?driveId={}", drive.id);
    let reply = api.call(Method::DELETE, &trash, BOB, None).await;
    assert_eq!(
        (reply.status, reply.code()),
        (StatusCode::FORBIDDEN, "forbidden")
    );

    let reply = api.call(Method::DELETE, &trash, OLGA, None).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.body, json!({"deleted": 1, "kept": 0}));
    assert_eq!(api.get(OLGA, &path).await.status, StatusCode::NOT_FOUND);
    let events = api.world.uow.events_of(EventKind::TrashEmptied).await;
    assert_eq!(events.len(), 1);

    let other = api.folder(OLGA, &root, "other").await;
    let reply = api
        .call(Method::DELETE, &format!("/v1/files/{other}"), OLGA, None)
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
}

/// Decision C9: `GET /v1/files` lists a folder (`parentId`) or searches (`q`), never both or
/// neither; search takes no folder-listing parameters, and `createdTime` orders search only.
#[tokio::test]
async fn listing_takes_exactly_one_of_parent_id_and_q() {
    let api = api();
    let (_, root) = api.home().await;
    let q = "q=mime%20%3D%20%22application%2Fpdf%22";
    let cases = [
        ("/v1/files".to_owned(), StatusCode::BAD_REQUEST),
        (
            format!("/v1/files?parentId={root}&{q}"),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!("/v1/files?{q}&trashed=true"),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!("/v1/files?{q}&foldersFirst=false"),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!("/v1/files?parentId={root}&orderBy=createdTime"),
            StatusCode::BAD_REQUEST,
        ),
        (format!("/v1/files?{q}&orderBy=createdTime"), StatusCode::OK),
        (format!("/v1/files?parentId={root}"), StatusCode::OK),
    ];
    for (path, status) in cases {
        let reply = api.get(ALICE, &path).await;
        assert_eq!(reply.status, status, "{path}: {}", reply.body);
        if status == StatusCode::BAD_REQUEST {
            assert_eq!(reply.code(), "invalid_request", "{path}");
        }
    }
}
