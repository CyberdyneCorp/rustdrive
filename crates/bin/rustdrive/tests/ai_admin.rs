//! `rustdrive admin ai status|check|purge` against a migrated database (change
//! `ai-metadata-pipeline`, task 4.3): the status shows the operator's settings, each tenant's
//! consent and use, and no key or address; the check sends the built-in sample and nothing
//! else, to a gateway of the test's own; and a purge that broke off is finished by the next.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (and `psql`); skipped when unset. No node is started:
//! the rows are inserted as provisioning and the use cases write them.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use axum::{Json, Router, extract::State};
use serde_json::{Value, json};
use support::node::{Cluster, TestDatabase};

const KEY: &str = "sk-not-a-real-key";
const NOTICE: &str = "Run by the tests.";
const TENANT: &str = "00000000-0000-4000-8000-0000000000ab";
const OTHER: &str = "00000000-0000-4000-8000-0000000000cd";
/// More than one batch of a purge (500).
const FILES: u32 = 620;

/// Two tenants; `org-a` consented and has [`FILES`] insight records, all without a document
/// and one of a file that waits, and asked for three files today.
fn provision() -> String {
    format!(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ('{TENANT}', 'org-a', 'A', 'aa', 'k', '\\x00', '\\x00', '\\x00'),
                ('{OTHER}', 'org-b', 'B', 'bb', 'k', '\\x00', '\\x00', '\\x00');
         INSERT INTO tenant_keks (tenant_id, version, wrapped, kms_key_id, state)
         VALUES ('{TENANT}', 1, '\\x00', 'k', 'active');
         INSERT INTO tenant_ai (tenant_id, provider_id, notice_sha256, consented_by, consented_at)
         VALUES ('{TENANT}', 'example', sha256('{NOTICE}'), 'ada', '2026-12-20T10:00:00Z');
         INSERT INTO blobs (tenant_id, id, object_key, size, refcount, wrapped_dek, kek_version,
                            cipher, segment_size)
         SELECT '{TENANT}', gen_random_uuid(), 't/aa/' || n, 1, 1, '\\x00', 1,
                'xchacha20poly1305', 65536
         FROM generate_series(1, {FILES}) n;
         INSERT INTO ai_insights (tenant_id, source_blob_id, state, reason, pipeline_version,
                                  provider_id)
         SELECT tenant_id, id, 'refused', 'no_text', 1, 'example' FROM blobs;
         UPDATE ai_insights SET state = 'waiting', reason = 'gateway_down', retry_at = now(),
                                node_id = gen_random_uuid(), version_id = gen_random_uuid(),
                                requested_by = 'ada'
         WHERE source_blob_id = (SELECT id FROM blobs LIMIT 1);
         INSERT INTO ai_usage (tenant_id, day, files, input_tokens, output_tokens)
         VALUES ('{TENANT}', (now() AT TIME ZONE 'UTC')::date, 3, 900, 80);"
    )
}

fn psql(url: &str, sql: &str) -> String {
    let out = Command::new("psql")
        .args([url, "-v", "ON_ERROR_STOP=1", "-tA", "-c", sql])
        .output()
        .expect("psql is needed");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{sql}: {stderr}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// Exit status, and what was printed on both outputs; neither ever has the key.
fn ran(out: &Output) -> (Option<i32>, String, String) {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert!(!stdout.contains(KEY) && !stderr.contains(KEY));
    (out.status.code(), stdout, stderr)
}

struct Env {
    cluster: Cluster,
    url: String,
    _dir: tempfile::TempDir,
}

impl Env {
    /// `None` without a database to test on. The gateway is one where nothing listens.
    fn new() -> Option<Self> {
        let Ok(admin_url) = std::env::var("RUSTDRIVE_TEST_DATABASE_URL") else {
            eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is unset");
            return None;
        };
        let dir = tempfile::tempdir().unwrap();
        let db = TestDatabase::new(&admin_url);
        let mut cluster = Cluster::without_object_store(db, "http://127.0.0.1:1", dir.path());
        for (key, value) in [
            ("ENABLED", "true"),
            ("BASE_URL", "http://127.0.0.1:1/v1"),
            ("ALLOW_HTTP", "true"),
            ("API_KEY", KEY),
            ("PROVIDER_ID", "example"),
            ("PROVIDER_NOTICE", NOTICE),
            ("MODELS__CHAT", "chat-v1"),
            ("MODELS__VISION", "vision-v1"),
            ("MODELS__OCR", "ocr-v1"),
        ] {
            cluster.set(&format!("RUSTDRIVE_AI__{key}"), value);
        }
        let url = cluster.database_url().to_owned();
        psql(&url, &provision());
        Some(Self {
            cluster,
            url,
            _dir: dir,
        })
    }

    fn ai(&self, args: &[&str]) -> (Option<i32>, String, String) {
        ran(&self.cluster.run(&[&["admin", "ai"], args].concat()))
    }

    fn count(&self, table: &str) -> u32 {
        let sql = format!("SELECT count(*) FROM {table}");
        psql(&self.url, &sql).parse().unwrap()
    }
}

#[test]
fn the_status_shows_consents_and_use_and_no_address() {
    let Some(mut env) = Env::new() else {
        return;
    };
    let (code, text, stderr) = env.ai(&["status"]);
    assert_eq!(code, Some(0), "{stderr}");
    for line in [
        "ai insights: on",
        "provider: example",
        "transport: NOT encrypted (http://)",
        "missing settings: none",
        "shard s0: 1 files wait for the gateway",
        "tenant org-a: consent in force since 2026-12-20T10:00:00Z; 3 files, 900 tokens sent and \
         80 received in 30 days",
        "tenant org-b: no consent; 0 files, 0 tokens sent and 0 received in 30 days",
    ] {
        assert!(text.lines().any(|l| l == line), "{line}\nnot in\n{text}");
    }
    assert!(!text.contains("127.0.0.1"), "{text}");

    env.cluster
        .set("RUSTDRIVE_AI__PROVIDER_NOTICE", "Run by someone else.");
    let (_, text, _) = env.ai(&["status"]);
    assert!(text.contains("tenant org-a: consent of 2026-12-20T10:00:00Z lapsed"));
    env.cluster.set("RUSTDRIVE_AI__ENABLED", "false");
    let (code, text, _) = env.ai(&["status"]);
    assert_eq!(code, Some(0));
    assert!(
        text.starts_with("ai insights: off (ai.enabled)\n"),
        "{text}"
    );
    let (code, _, stderr) = env.ai(&["check"]);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("ai.enabled is false"), "{stderr}");
}

#[test]
fn an_interrupted_purge_is_finished_by_the_next() {
    let Some(env) = Env::new() else {
        return;
    };
    let (code, _, stderr) = env.ai(&["purge", "--tenant", "org-x"]);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("no tenant for organization"), "{stderr}");

    // The database refuses to delete the last content's record: the second batch fails.
    psql(
        &env.url,
        "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN RAISE EXCEPTION 'refused by the test'; END $$;
         DO $$ BEGIN EXECUTE format('CREATE TRIGGER refuse BEFORE DELETE ON ai_insights
             FOR EACH ROW WHEN (OLD.source_blob_id = %L) EXECUTE FUNCTION refuse()',
             (SELECT source_blob_id FROM ai_insights ORDER BY source_blob_id DESC LIMIT 1));
         END $$;",
    );
    let (code, _, stderr) = env.ai(&["purge"]);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("run it again to finish"), "{stderr}");
    let left = env.count("ai_insights");
    assert_eq!(left, FILES - 500, "the first batch stays deleted");

    psql(&env.url, "DROP TRIGGER refuse ON ai_insights");
    let (code, text, stderr) = env.ai(&["purge"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        text.contains(&format!(
            "tenant org-a: {left} insights purged (0 with a summary)\n"
        )),
        "{text}"
    );
    assert!(text.contains("tenant org-b: 0 insights purged"), "{text}");
    assert_eq!(env.count("ai_insights"), 0);
    assert_eq!(env.count("blobs"), FILES, "the files stay");
    let audited = "events WHERE kind = 'ai.purged' AND audited
                   AND actor_id = 'operator:cli' AND payload->>'cause' = 'operator'";
    assert_eq!(env.count(audited), 3, "two batches of A, and B's empty one");
}

// --- check -----------------------------------------------------------------------------------

/// What the gateway was sent, and the status it answers with.
#[derive(Clone)]
struct Gateway {
    status: StatusCode,
    received: Arc<Mutex<Vec<Value>>>,
}

async fn answer(
    State(gateway): State<Gateway>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    gateway.received.lock().unwrap().push(body);
    let content = json!({"summary": "A MARKED ANSWER", "labels": [], "language": "en"});
    let completion = json!({
        "choices": [{"message": {"content": content.to_string()}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 5, "completion_tokens": 3},
    });
    (gateway.status, Json(completion))
}

impl Gateway {
    /// Serves on a port of its own and points `cluster` at it.
    async fn start(cluster: &mut Cluster, status: StatusCode) -> Self {
        let gateway = Self {
            status,
            received: Arc::default(),
        };
        let app = Router::new().fallback(answer).with_state(gateway.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        cluster.set("RUSTDRIVE_AI__BASE_URL", &base);
        gateway
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_sends_only_the_built_in_sample() {
    let Some(mut env) = Env::new() else {
        return;
    };
    let gateway = Gateway::start(&mut env.cluster, StatusCode::OK).await;
    let (code, text, stderr) = env.ai(&["check"]);
    assert_eq!(code, Some(0), "{stderr}");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4, "{text}");
    for (line, model) in lines.iter().zip([
        "text (chat-v1): answered in ",
        "pictures (vision-v1): answered in ",
        "text in pictures (ocr-v1): answered in ",
        "embeddings: not configured",
    ]) {
        assert!(line.starts_with(model), "{text}");
    }
    assert!(!text.contains("MARKED") && !text.contains("127.0.0.1"));

    // Text and picture are the adapter's constants: a text about Rustdrive itself, and one
    // picture, the same for both models.
    let received = gateway.received.lock().unwrap().clone();
    assert_eq!(received.len(), 3);
    let user = |n: usize| &received[n]["messages"].as_array().unwrap().last().unwrap()["content"];
    let sample = "Rustdrive connection test. This sentence is not from a file.";
    assert_eq!(user(0), sample);
    let picture = |n: usize| {
        let parts = user(n).as_array().unwrap();
        let urls: Vec<_> = parts
            .iter()
            .filter_map(|p| p["image_url"]["url"].as_str())
            .collect();
        assert_eq!(urls.len(), 1);
        urls[0].to_owned()
    };
    assert_eq!(picture(1), picture(2));
    let sent = Value::Array(received.clone()).to_string();
    assert!(!sent.contains("org-a") && !sent.contains(TENANT));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_check_exits_1_and_says_why() {
    let Some(mut env) = Env::new() else {
        return;
    };
    let (code, text, stderr) = env.ai(&["check"]);
    assert_eq!(code, Some(1));
    assert_eq!(text.matches("could not be reached").count(), 3, "{text}");
    assert!(stderr.contains("3 of the checks failed"), "{stderr}");
    assert!(!text.contains("127.0.0.1") && !stderr.contains("127.0.0.1"));

    let gateway = Gateway::start(&mut env.cluster, StatusCode::UNAUTHORIZED).await;
    let (code, text, _) = env.ai(&["check"]);
    assert_eq!(code, Some(1));
    assert_eq!(
        text.matches("refused the key (status 401)").count(),
        3,
        "{text}"
    );
    assert_eq!(gateway.received.lock().unwrap().len(), 3);
}
