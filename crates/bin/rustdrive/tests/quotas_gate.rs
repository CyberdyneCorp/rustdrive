//! The exit gate of storage quotas (change `quotas-usage-metering`, task 7.3) on a served
//! `api,worker` node with a plan table, PostgreSQL and an S3 store. `U` is a fifth of the upload
//! (1 GiB at the full size); plan `pro` holds `6 U`, the fallback plan 1 MiB:
//!
//! - the organization's plan comes from the entitlement directory, which the test issuer answers
//!   in place of Pyloros (the pinned Pyloros refuses a service client there; the contract test
//!   `tests/pyloros/entitlements_contract.py` covers the real one);
//! - a `5 U` resumable upload into `6 U` free is accepted and reserves its length; a second one
//!   is refused at creation with 507 and reserves nothing; the first one then finishes, though
//!   its organization has only `1 U` left;
//! - crossing 80 % delivers one `quota.warning` to an admin's webhook, its signature valid;
//! - whatever the upload's size, two 5 GiB sessions are declared into exactly 6 GiB free: the
//!   first is accepted, the second refused (no content is sent for either);
//! - while the issuer is down, a refused plan sync keeps `pro` and its limit, uploads that fit
//!   go on and one that does not is refused;
//! - drift injected into the counter is corrected by the worker's reconcile, and counted.
//!
//! The gate's other parts run elsewhere: the race near the limit and the counter sweep (tasks
//! 2.8 and 2.9) with the workspace tests (`ci.yml`), the WebDAV and S3 refusals in `compat.yml`.
//!
//! Ignored by default. It needs `RUSTDRIVE_TEST_DATABASE_URL` (a role that may create
//! databases, and `psql`) and `RUSTDRIVE_CONFORMANCE_ENDPOINT` (an S3 store with the dev
//! credentials), as the compose stack's `postgres` and `rustfs-single` offer.
//! `RUSTDRIVE_QUOTAS_GATE_BYTES` is the upload's size, 5 GiB by default (what the nightly
//! workflow runs), a multiple of 20 MiB from 100 MiB up; `quotas.yml` uploads 320 MiB on pull
//! requests.
//!
//! ```text
//! cargo test --release -p rustdrive --test quotas_gate -- --ignored --nocapture
//! ```
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::future::Future;
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aws_lc_rs::hmac;
use axum::body::Bytes;
use axum::http::HeaderMap;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rustdrive_client::types::drives::DriveKind;
use rustdrive_client::types::usage::{AdminUsage, Usage};
use rustdrive_client::types::webhooks::{CreateWebhookRequest, WebhookFilter};
use rustdrive_client::types::{ErrorCode, PageQuery};
use rustdrive_client::{Client, Error, NewUpload, UploadTarget};
use serde_json::Value;
use sqlx::{AssertSqlSafe, Connection as _, PgConnection};
use uuid::Uuid;

use support::issuer::TestIssuer;
use support::node::{Cluster, Node, TestDatabase};

const DEFAULT_BYTES: u64 = 5 << 30;
const GIB: u64 = 1 << 30;
/// Sent per `PATCH`; a multiple of the server's chunk multiple (5 MiB).
const CHUNK: u64 = 20 << 20;
const FALLBACK_LIMIT: u64 = 1 << 20;
const REQUEST_TIMEOUT: Duration = Duration::from_mins(10);
/// A job, a webhook delivery: seconds on a busy runner.
const SOON: Duration = Duration::from_secs(60);
/// The reconcile ticks once a minute.
const RECONCILED: Duration = Duration::from_secs(150);

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs PostgreSQL and an S3 store; quotas.yml and nightly.yml run it with --ignored"]
async fn the_quotas_exit_gate() {
    let size = upload_size();
    let gate = Gate::start(size).await;
    gate.the_plan_comes_from_the_directory().await;
    let receiver = gate.subscribe().await;
    gate.the_second_large_upload_is_refused().await;
    receiver.the_warning_arrives_signed(gate.stored).await;
    gate.five_gib_are_declared_into_six().await;
    gate.an_outage_keeps_the_plan().await;
    gate.injected_drift_is_corrected().await;
}

fn required(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set for this test"))
}

fn upload_size() -> u64 {
    let size = std::env::var("RUSTDRIVE_QUOTAS_GATE_BYTES")
        .map_or(DEFAULT_BYTES, |v| v.parse().expect("a byte count"));
    assert!(
        size >= 5 * CHUNK && size.is_multiple_of(CHUNK),
        "RUSTDRIVE_QUOTAS_GATE_BYTES must be a multiple of {CHUNK}, five at least"
    );
    size
}

fn client(url: &str, token: &str) -> Client {
    let http = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .unwrap();
    Client::with_http(http, url).unwrap().with_token(token)
}

/// Retries `probe` until it answers `Some`.
async fn until<T, F>(within: Duration, what: &str, mut probe: impl FnMut() -> F) -> T
where
    F: Future<Output = Option<T>>,
{
    let start = Instant::now();
    loop {
        if let Some(found) = probe().await {
            return found;
        }
        assert!(start.elapsed() < within, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// The served node and an organization of two: the member uploads, the admin watches.
struct Gate {
    // Dropped in order: the node before the cluster, which drops the database.
    node: Node,
    cluster: Cluster,
    issuer: Arc<TestIssuer>,
    org: String,
    member: Client,
    admin: Client,
    /// Where the member uploads.
    folder: Uuid,
    /// The large upload, `5 U`.
    stored: u64,
    /// Plan `pro`, `6 U`.
    limit: u64,
    _dir: tempfile::TempDir,
}

impl Gate {
    async fn start(stored: u64) -> Self {
        let limit = stored / 5 * 6;
        let dir = tempfile::tempdir().unwrap();
        let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
        let org = Uuid::new_v4().to_string();
        issuer.entitle(&org, "pro");
        let database = TestDatabase::new(&required("RUSTDRIVE_TEST_DATABASE_URL"));
        let s3 = required("RUSTDRIVE_CONFORMANCE_ENDPOINT");
        let mut cluster = Cluster::new(database, &s3, &issuer.url, dir.path()).await;
        for (key, value) in [
            ("RUSTDRIVE_DATABASE__MAX_CONNECTIONS", "30"),
            (
                "RUSTDRIVE_QUOTAS__PLANS__FREE__STORAGE_BYTES",
                &FALLBACK_LIMIT.to_string(),
            ),
            (
                "RUSTDRIVE_QUOTAS__PLANS__PRO__STORAGE_BYTES",
                &limit.to_string(),
            ),
            ("RUSTDRIVE_QUOTAS__PLAN_SOURCE", "pyloros"),
            ("RUSTDRIVE_AUTHZ__PYLOROS__URL", &issuer.url),
            ("RUSTDRIVE_AUTHZ__PYLOROS__CLIENT_ID", "gate"),
            ("RUSTDRIVE_AUTHZ__PYLOROS__CLIENT_SECRET", "gate"),
            ("RUSTDRIVE_VIRUS_SCAN__BACKEND", "fake"),
            ("RUSTDRIVE_VIRUS_SCAN__ALLOW_FAKE", "true"),
            // The receiver is local (the development overrides of the egress guard).
            ("RUSTDRIVE_EGRESS__ALLOW_HTTP", "true"),
            ("RUSTDRIVE_EGRESS__ALLOW_PRIVATE_TARGETS", "true"),
            ("RUSTDRIVE_WEBHOOKS__DISPATCH_INTERVAL_MS", "200"),
        ] {
            cluster.set(key, value);
        }
        let node = cluster.start("api,worker").await;
        // The webhook's owner needs a UUID subject for the role read of each delivery.
        let lifetime = Duration::from_hours(6);
        let subject = || Uuid::new_v4().to_string();
        let member = issuer.member_token(&subject(), &org, lifetime);
        let admin = issuer.admin_token(&subject(), &org, lifetime);
        let member = client(&node.url(), &member);
        Self {
            folder: personal_root(&member).await,
            admin: client(&node.url(), &admin),
            member,
            node,
            cluster,
            issuer,
            org,
            stored,
            limit,
            _dir: dir,
        }
    }

    async fn usage(&self) -> Usage {
        self.member.get_usage().await.unwrap()
    }

    /// The organization's stored and pending bytes.
    async fn counted(&self) -> (u64, u64) {
        let usage = self.usage().await;
        (usage.tenant.used_bytes, usage.tenant.pending_bytes)
    }

    /// The new tenant's queued sync puts it on the plan its organization was granted.
    async fn the_plan_comes_from_the_directory(&self) {
        let usage = until(SOON, "plan pro", || async {
            let usage = self.usage().await;
            (usage.tenant.plan.as_deref() == Some("pro")).then_some(usage)
        })
        .await;
        assert_eq!(usage.tenant.limit_bytes, Some(self.limit));
        assert!(usage.enforced);
    }

    /// An admin's webhook on `quota.warning`, with its receiver.
    async fn subscribe(&self) -> Receiver {
        let mut receiver = Receiver::start();
        let request = CreateWebhookRequest {
            target_url: receiver.url.clone(),
            filter: WebhookFilter {
                kinds: vec!["quota.warning".into()],
                ..WebhookFilter::default()
            },
        };
        receiver.secret = self.admin.create_webhook(&request).await.unwrap().secret;
        receiver
    }

    /// Starts a resumable upload of `length` bytes in the member's drive.
    async fn declare(&self, length: u64) -> Result<Uuid, Error> {
        let upload = NewUpload {
            target: UploadTarget::NewFile {
                parent_id: self.folder,
                name: format!("gate-{}.bin", Uuid::new_v4()),
            },
            length,
            mime_type: Some("application/octet-stream".into()),
        };
        self.member.create_upload(&upload).await
    }

    /// Sends every byte of `upload`.
    async fn send(&self, upload: Uuid, length: u64) {
        let chunk = Bytes::from(vec![7; usize::try_from(CHUNK).unwrap()]);
        for offset in (0..length).step_by(usize::try_from(CHUNK).unwrap()) {
            let sent = self.member.append_chunk(upload, offset, chunk.clone());
            assert_eq!(sent.await.unwrap().offset, offset + CHUNK);
        }
    }

    async fn the_second_large_upload_is_refused(&self) {
        let first = self.declare(self.stored).await.unwrap();
        assert_eq!(self.counted().await, (0, self.stored), "reserved");
        let refused = self.declare(self.stored).await;
        assert_refused(refused, self.limit, self.stored);
        assert_eq!(self.counted().await, (0, self.stored), "nothing more");

        eprintln!("uploading {} bytes", self.stored);
        self.send(first, self.stored).await;
        let usage = self.usage().await.tenant;
        assert_eq!((usage.used_bytes, usage.pending_bytes), (self.stored, 0));
        assert_eq!(usage.level, 80);
    }

    /// The gate's real figures, at any upload size: 5 GiB, twice, into 6 GiB free.
    async fn five_gib_are_declared_into_six(&self) {
        let limit = self.stored + 6 * GIB;
        self.override_limit(&["--bytes", &limit.to_string()]);
        let first = self.declare(5 * GIB).await.unwrap();
        assert_refused(self.declare(5 * GIB).await, limit, 5 * GIB);
        assert_eq!(self.counted().await, (self.stored, 5 * GIB));
        self.member.terminate_upload(first).await.unwrap();
        assert_eq!(self.counted().await, (self.stored, 0), "released");
        self.override_limit(&["--clear"]);
    }

    fn override_limit(&self, value: &[&str]) {
        let mut args = vec!["admin", "quota", "override", "--tenant", &self.org];
        args.extend(["--reason", "gate"]);
        args.extend(value);
        let out = self.cluster.run(&args);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?}: {stderr}");
    }

    async fn an_outage_keeps_the_plan(&self) {
        self.issuer.set_down(true);
        self.admin.refresh_plan().await.unwrap();
        let usage: AdminUsage = until(SOON, "a failed plan sync", || async {
            let usage = self.admin.get_admin_usage().await.unwrap();
            usage.sync_error.is_some().then_some(usage)
        })
        .await;
        assert_eq!(usage.tenant.plan.as_deref(), Some("pro"), "{usage:?}");
        assert_eq!(usage.tenant.limit_bytes, Some(self.limit), "{usage:?}");

        let upload = self.declare(CHUNK).await;
        self.send(upload.unwrap(), CHUNK).await;
        assert_eq!(self.counted().await, (self.stored + CHUNK, 0));
        assert_refused(self.declare(self.stored).await, self.limit, self.stored);
        self.issuer.set_down(false);
    }

    /// 12,345 bytes no version backs, on a tenant due for its reconcile.
    async fn injected_drift_is_corrected(&self) {
        let (used, _) = self.counted().await;
        let corrections = "rustdrive_usage_corrections_total{scope=\"tenant\"}";
        assert_eq!(self.node.metric(corrections).await, 0);
        let url = self.cluster.database_url();
        let sql = "UPDATE tenant_usage SET logical_bytes = logical_bytes + 12345,
                                           reconciled_at = now() - interval '1 day'";
        let mut conn = PgConnection::connect(url).await.unwrap();
        sqlx::raw_sql(AssertSqlSafe(sql))
            .execute(&mut conn)
            .await
            .unwrap();
        assert_eq!(self.counted().await, (used + 12_345, 0), "drifted");
        until(RECONCILED, "the reconcile", || async {
            (self.counted().await == (used, 0)).then_some(())
        })
        .await;
        until(SOON, "the correction in /metrics", || async {
            (self.node.metric(corrections).await == 1).then_some(())
        })
        .await;
    }
}

async fn personal_root(client: &Client) -> Uuid {
    let drives = client.list_drives(&PageQuery::default()).await.unwrap();
    let personal = drives.drives.iter().find(|d| d.kind == DriveKind::Personal);
    personal.expect("a personal drive").root_id
}

/// 507 `quota_exceeded` for the organization, with its limit and what was asked for.
fn assert_refused(result: Result<Uuid, Error>, limit: u64, required: u64) {
    let err = result.expect_err("past the limit");
    assert_eq!(
        (err.status(), err.code()),
        (Some(507), Some(ErrorCode::QuotaExceeded)),
        "{err}"
    );
    let problem = serde_json::to_value(err.problem().unwrap()).unwrap();
    assert_eq!(problem["scope"], "tenant", "{problem}");
    assert_eq!(problem["limitBytes"], limit, "{problem}");
    assert_eq!(problem["requiredBytes"], required, "{problem}");
}

/// A webhook receiver: every delivery, as it arrived.
struct Receiver {
    url: String,
    secret: String,
    deliveries: Arc<Mutex<Vec<(HeaderMap, Bytes)>>>,
}

impl Receiver {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/warnings", listener.local_addr().unwrap());
        let deliveries = Arc::<Mutex<Vec<_>>>::default();
        let received = deliveries.clone();
        let app = axum::Router::new().route(
            "/warnings",
            axum::routing::post(move |headers: HeaderMap, body: Bytes| async move {
                received.lock().unwrap().push((headers, body));
            }),
        );
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self {
            url,
            secret: String::new(),
            deliveries,
        }
    }

    /// One `quota.warning` at 80 %, for the organization holding `stored` bytes.
    async fn the_warning_arrives_signed(&self, stored: u64) {
        let received = until(SOON, "the quota.warning delivery", || async {
            let received = self.deliveries.lock().unwrap().clone();
            (!received.is_empty()).then_some(received)
        })
        .await;
        assert_eq!(received.len(), 1);
        let (headers, body) = &received[0];
        verify(&self.secret, headers, body);
        let event: Value = serde_json::from_slice(body).unwrap();
        assert_eq!(event["type"], "quota.warning", "{event}");
        let fields = &event["data"]["fields"];
        assert_eq!(fields["scope"], "tenant", "{event}");
        assert_eq!(fields["level"], 80, "{event}");
        assert_eq!(fields["usedBytes"], stored, "{event}");
        assert_eq!(fields["plan"], "pro", "{event}");
    }
}

/// Checks a delivery as docs/api/webhooks.md tells receivers to: `webhook-signature` is `v1,`
/// and the base64 HMAC-SHA256 of `webhook-id.webhook-timestamp.body`.
fn verify(secret: &str, headers: &HeaderMap, body: &[u8]) {
    let header = |name: &str| headers[name].to_str().unwrap();
    let key = STANDARD
        .decode(secret.strip_prefix("whsec_").unwrap())
        .unwrap();
    let mut signed = format!("{}.{}.", header("webhook-id"), header("webhook-timestamp"));
    signed.push_str(std::str::from_utf8(body).unwrap());
    let signature = header("webhook-signature").strip_prefix("v1,").unwrap();
    hmac::verify(
        &hmac::Key::new(hmac::HMAC_SHA256, &key),
        signed.as_bytes(),
        &STANDARD.decode(signature).unwrap(),
    )
    .expect("the webhook's signature");
}
