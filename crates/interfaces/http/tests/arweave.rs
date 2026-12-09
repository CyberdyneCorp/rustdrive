//! `POST /v1/files/{fileId}/arweave` and `GET /v1/admin/credits` (phase 6, tasks 3.3, 3.5,
//! 3.6 and 3.8) over the fakes: the estimate uploads nothing, the confirmation answers 202
//! `pending`, a reused token 409, short credits 402 with the balance, the permission 403, an
//! unreadable file 404, Arweave off 503; the upload job sends the ciphertext tagged
//! `Encrypted: true` or a content-free proof; a shredded version downloads 410; tenant admins
//! read the balance and the ledger. Runs with either authorization backend.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::jobs::JobHandler;
use rustdrive_application::ports::arweave::Tag;
use rustdrive_application::ports::job_queue::{Job, JobState};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::usecases::arweave::upload::{self, ArchiveJobPorts, UploadJob};
use rustdrive_application::usecases::credits;
use rustdrive_application::usecases::download::testing::{SeededFile, seed_file};
use rustdrive_application::usecases::keys::{KeyManager, ShredTarget, operator};
use rustdrive_domain::{EventKind, Permission, Role, Scope, SubjectId, Winston};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const MEMBER: &str = "member-token";
const MALLORY: &str = "mallory-token";
const ADMIN: &str = "admin-token";
const READER: &str = "reader-token";
const SCOPED_MEMBER: &str = "admin-scoped-member-token";
const CONTENT: &[u8] = b"board minutes: plaintext that must never reach Arweave";

struct Api {
    world: FakeWorld,
    app: axum::Router,
    file: SeededFile,
}

/// Alice holds `drive.storage.arweave_upload` and owns a file; the tenant has 10^6 winston.
async fn api() -> Api {
    api_with(true).await
}

async fn api_with(arweave_on: bool) -> Api {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    let mut alice = world.ctx("alice");
    alice.permissions.insert(Permission::ArweaveUpload);
    auth.insert(ALICE, alice);
    auth.insert(MEMBER, world.ctx("alice"));
    let mut mallory = world.ctx("mallory");
    mallory.permissions.insert(Permission::ArweaveUpload);
    auth.insert(MALLORY, mallory);
    auth.insert(ADMIN, world.admin_ctx("root"));
    let mut reader = world.ctx("alice");
    reader.permissions.insert(Permission::ArweaveUpload);
    reader.scopes = BTreeSet::from([Scope::Read]);
    auth.insert(READER, reader);
    // Every scope and permission, but the member role.
    let mut scoped = world.admin_ctx("dave");
    scoped.roles = BTreeSet::from([Role::Member]);
    auth.insert(SCOPED_MEMBER, scoped);
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    let app = router(health, state);
    let app = if arweave_on {
        rustdrive_http::publishing::layer(app, world.publishing())
    } else {
        app
    };
    let (_, root) = world.personal_drive("alice").await;
    let file = seed_file(&world, &root, "minutes.txt", &[CONTENT], 16).await;
    let s = &world.services;
    let operator = SubjectId::new("operator:cli");
    let amount = Winston::new(1_000_000);
    let org = rustdrive_domain::OrgId::new(format!("org-{}", world.tenant()));
    credits::grant(&*s.uow, &*s.clock, &org, amount, &operator)
        .await
        .unwrap();
    Api { world, app, file }
}

impl Api {
    async fn call(
        &self,
        method: Method,
        uri: &str,
        token: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"));
        let req = match body {
            Some(json) => builder
                .header("content-type", "application/json")
                .body(Body::from(json.to_string())),
            None => builder.body(Body::empty()),
        };
        let res = self.app.clone().oneshot(req.unwrap()).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn archive_uri(&self) -> String {
        format!("/v1/files/{}/arweave", self.file.node.id)
    }

    async fn archive(&self, token: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::POST, &self.archive_uri(), token, Some(body))
            .await
    }

    /// Estimates then confirms; returns the confirmation's answer.
    async fn estimate_and_confirm(&self, mode: &str) -> (StatusCode, Value) {
        let (status, estimate) = self.archive(ALICE, json!({ "mode": mode })).await;
        assert_eq!(status, StatusCode::OK, "{estimate}");
        let token = estimate["confirmationToken"].as_str().unwrap();
        self.archive(ALICE, json!({ "mode": mode, "confirmationToken": token }))
            .await
    }

    async fn run_uploads(&self) {
        let ports = ArchiveJobPorts::new(
            &self.world.services,
            self.world.arweave.clone(),
            self.world.publishing().arweave_settings,
        );
        let handler = UploadJob::new(ports);
        for job in self.queued(upload::KIND).await {
            handler.run(&job).await.unwrap();
        }
    }

    async fn queued(&self, kind: &str) -> Vec<Job> {
        let state = self.world.uow.shared_state();
        let state = state.lock().await;
        let jobs = state.jobs.jobs.values();
        jobs.filter(|j| j.kind == kind && j.state == JobState::Queued)
            .cloned()
            .collect()
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[tokio::test]
async fn the_estimate_uploads_nothing_and_its_token_confirms_once() {
    let api = api().await;
    let (status, estimate) = api.archive(ALICE, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{estimate}");
    assert_eq!(estimate["mode"], "full");
    assert_eq!(estimate["permanent"], true);
    assert_eq!(estimate["balance"], "1000000");
    assert!(estimate["size"].as_u64().unwrap() > CONTENT.len() as u64);
    let cost: u64 = estimate["cost"].as_str().unwrap().parse().unwrap();
    assert!(cost > 0);
    assert!(estimate["notice"].as_str().unwrap().contains("permanent"));
    assert!(estimate["expiresAt"].is_string());
    assert_eq!(api.world.arweave.items().len(), 0);

    let token = estimate["confirmationToken"].as_str().unwrap();
    let confirm = json!({ "mode": "full", "confirmationToken": token });
    let (status, archive) = api.archive(ALICE, confirm.clone()).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{archive}");
    assert_eq!(archive["state"], "pending");
    assert_eq!(archive["cost"], estimate["cost"]);
    assert_eq!(archive["versionId"], api.file.current().id.to_string());
    assert_eq!(archive["shredded"], false);
    assert_eq!(archive["requestedBy"], "alice");

    let (status, problem) = api.archive(ALICE, confirm).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(problem["code"], "confirmation_invalid");
    assert_eq!(api.queued(upload::KIND).await.len(), 1);
    let events = api
        .world
        .uow
        .events_of(EventKind::ArweaveArchiveRequested)
        .await;
    assert_eq!(events.len(), 1);
    assert!(events[0].audited);
    assert_eq!(events[0].payload["cost"], estimate["cost"]);
}

#[tokio::test]
async fn the_permission_and_read_access_are_checked() {
    let api = api().await;
    let (status, problem) = api.archive(MEMBER, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(problem["code"], "forbidden");
    let (status, problem) = api.archive(MALLORY, json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{problem}");
}

#[tokio::test]
async fn short_credits_are_402_with_the_balance_and_upload_nothing() {
    let api = api().await;
    api.world.arweave.set_price_per_byte(1_000_000);
    let (status, estimate) = api.archive(ALICE, json!({ "mode": "full" })).await;
    assert_eq!(status, StatusCode::OK);
    let token = estimate["confirmationToken"].as_str().unwrap();
    let confirm = json!({ "mode": "full", "confirmationToken": token });
    let (status, problem) = api.archive(ALICE, confirm).await;
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED, "{problem}");
    assert_eq!(problem["code"], "insufficient_credits");
    assert_eq!(problem["balance"], "1000000");
    assert_eq!(problem["required"], estimate["cost"]);
    assert_eq!(api.queued(upload::KIND).await.len(), 0);
    api.run_uploads().await;
    assert_eq!(api.world.arweave.items().len(), 0);
}

#[tokio::test]
async fn arweave_off_is_503_after_the_access_checks() {
    let api = api_with(false).await;
    let (status, problem) = api.archive(ALICE, json!({})).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{problem}");
    assert_eq!(problem["code"], "unavailable");
    let (status, _) = api.archive(MALLORY, json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_full_item_is_the_ciphertext_tagged_encrypted() {
    let api = api().await;
    let (status, _) = api.estimate_and_confirm("full").await;
    assert_eq!(status, StatusCode::ACCEPTED);
    api.run_uploads().await;
    let item = api.world.arweave.items().pop().unwrap();
    assert!(item.tags.contains(&Tag::new("Encrypted", "true")));
    assert!(item.tags.contains(&Tag::new("App-Name", "Rustdrive")));
    let blobs = &api.world.blobs;
    let stored: Vec<_> = blobs
        .keys()
        .iter()
        .map(|k| blobs.object(k).unwrap())
        .collect();
    assert!(
        stored.contains(&item.data),
        "the data equals the stored ciphertext"
    );
    assert!(!contains(&item.data, CONTENT));
}

#[tokio::test]
async fn the_anchor_item_holds_only_the_digest_size_type_and_time() {
    let api = api().await;
    let (status, archive) = api.estimate_and_confirm("anchor").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{archive}");
    assert_eq!(archive["mode"], "anchor");
    api.run_uploads().await;
    let item = api.world.arweave.items().pop().unwrap();
    let proof: Value = serde_json::from_slice(&item.data).unwrap();
    let mut keys: Vec<&String> = proof.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(keys, ["at", "mimeType", "sha256", "size"]);
    assert_eq!(proof["size"], CONTENT.len());
    assert!(!contains(&item.data, CONTENT));
}

/// Task 3.5: once the version is crypto-shredded its content is gone (410).
#[tokio::test]
async fn a_shredded_archived_version_downloads_410() {
    let api = api().await;
    api.estimate_and_confirm("full").await;
    api.run_uploads().await;
    let keys = KeyManager::from_services(&api.world.services);
    let target = ShredTarget::Blob {
        version: api.file.current().id,
    };
    keys.shred(api.world.tenant(), &operator(), target)
        .await
        .unwrap();
    let uri = format!("/v1/files/{}/content", api.file.node.id);
    let (status, problem) = api.call(Method::GET, &uri, ALICE, None).await;
    assert_eq!(status, StatusCode::GONE);
    assert_eq!(problem["code"], "content_destroyed");
    let (status, problem) = api.archive(ALICE, json!({})).await;
    assert_eq!(status, StatusCode::GONE, "{problem}");
}

#[tokio::test]
async fn tenant_admins_read_the_balance_and_ledger_and_members_get_403() {
    let api = api().await;
    let (status, _) = api.estimate_and_confirm("full").await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let (status, page) = api
        .call(Method::GET, "/v1/admin/credits?pageSize=1", ADMIN, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let balance: u64 = page["balance"].as_str().unwrap().parse().unwrap();
    assert!(balance < 1_000_000);
    assert_eq!(page["ledger"][0]["kind"], "reserve");
    assert_eq!(page["ledger"][0]["refKind"], "arweave_archive");
    assert_eq!(page["ledger"][0]["actor"], "alice");
    let next = page["nextPageToken"].as_str().unwrap();
    let uri = format!("/v1/admin/credits?pageSize=1&pageToken={next}");
    let (status, rest) = api.call(Method::GET, &uri, ADMIN, None).await;
    assert_eq!(status, StatusCode::OK, "{rest}");
    assert_eq!(rest["ledger"][0]["kind"], "grant");
    assert_eq!(rest["ledger"][0]["amount"], "1000000");
    assert_eq!(rest["ledger"][0]["actor"], "operator:cli");
    assert!(rest.get("nextPageToken").is_none());

    let (status, problem) = api
        .call(Method::GET, "/v1/admin/credits", ALICE, None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(problem["code"], "insufficient_scope");
    let (status, problem) = api
        .call(Method::GET, "/v1/admin/credits", SCOPED_MEMBER, None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(problem["code"], "forbidden");
}

/// The order the phase-6 contract fixed: authentication, scope, permission, then access.
#[tokio::test]
async fn authentication_and_the_write_scope_come_first() {
    let api = api().await;
    for (method, uri, body) in [
        (
            Method::POST,
            api.archive_uri(),
            Body::from(r#"{"mode":"anchor"}"#),
        ),
        (Method::GET, "/v1/admin/credits".to_owned(), Body::empty()),
    ] {
        let req = Request::builder()
            .method(method)
            .uri(&uri)
            .header("content-type", "application/json")
            .body(body)
            .unwrap();
        let res = api.app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{uri}");
    }
    let (status, problem) = api.archive(READER, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(problem["code"], "insufficient_scope");
}
