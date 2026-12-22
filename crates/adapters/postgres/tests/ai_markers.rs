//! What a file says, a prompt or an answer appears nowhere but in encrypted blobs
//! (ai-metadata-pipeline task 3.8, AI16): not in a log line, a job row, an event, an error or any
//! other table, whether insights are made, refused or fail. A marker is put in the file and in
//! every answer and looked for everywhere; two controls leak it on purpose and must be found.
//!
//! The gateway's adapter has its own test of this kind (`ai-gateway/tests/logs.rs`).
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser); skipped otherwise.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod holds_support;
mod moves_support;
mod usage_support;

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::fakes::FakeModelGateway;
use rustdrive_application::ports::model_gateway::{
    EmbedBatch, Embeddings, GatewayError, ModelAnswer, ModelContent, ModelGateway, ModelOperation,
    ModelPicture, OutputBudget, TokenUsage,
};
use rustdrive_application::usecases::ai::{
    delete_insights, read_insights, request_insights, status, withdraw_consent,
};
use rustdrive_domain::{Description, LabelName, NodeId, Transcript};

use holds_support::{Stack, stack};

const IN_FILE: &str = "marker-in-the-file";
const IN_ANSWER: &str = "marker-in-an-answer";

/// What the gateway answers, request by request.
type Script = Vec<Result<String, GatewayError>>;

/// Everything logged by this thread, at every level.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Logs {
    fn capture(&self) -> tracing::subscriber::DefaultGuard {
        let writer = self.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::set_default(subscriber)
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

/// What the test saw besides the database: the logs, and every error and outcome as text.
#[derive(Default)]
struct Seen {
    logs: Logs,
    said: Vec<String>,
}

impl Seen {
    fn say(&mut self, what: &impl std::fmt::Debug) {
        self.said.push(format!("{what:?}"));
    }

    fn fail<T: std::fmt::Debug>(&mut self, result: &Result<T, AppError>) {
        if let Err(err) = result {
            self.said.push(err.to_string());
        }
        self.say(result);
    }

    /// Every place that shows a marker.
    async fn leaks(&self, s: &Stack) -> Vec<String> {
        let mut leaks = Vec::new();
        let shows = |text: &str| text.contains(IN_FILE) || text.contains(IN_ANSWER);
        if let Some(line) = self.logs.text().lines().find(|line| shows(line)) {
            eprintln!("logged: {line}");
            leaks.push("logs".to_owned());
        }
        if self.said.iter().any(|text| shows(text)) {
            leaks.push("errors".to_owned());
        }
        leaks.extend(tables_with_a_marker(s).await);
        leaks
    }
}

/// The tables with a marker in any column, as text or as bytes.
async fn tables_with_a_marker(s: &Stack) -> Vec<String> {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables
         WHERE table_schema = 'public' AND table_type = 'BASE TABLE' ORDER BY 1",
    )
    .fetch_all(s.db.pool())
    .await
    .unwrap();
    assert!(tables.len() > 40, "{tables:?}");
    let mut found = Vec::new();
    for table in tables {
        // `table` comes from the catalog, not from input. The markers are bound: sqlx logs the
        // statements, and those lines are searched too.
        let sql = format!(
            "SELECT count(*) FROM \"{table}\" t, unnest($1::text[]) marker
             WHERE strpos(t::text, marker) > 0
                OR strpos(t::text, encode(marker::bytea, 'hex')) > 0"
        );
        let rows: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind([IN_FILE, IN_ANSWER].map(str::to_owned).to_vec())
            .fetch_one(s.db.pool())
            .await
            .unwrap();
        if rows > 0 {
            found.push(table);
        }
    }
    found
}

/// Runs what `answers` say through a job for a new file, then asks and reads.
async fn describe(
    s: &Stack,
    seen: &mut Seen,
    file: NodeId,
    (gateway, answers): (Arc<dyn ModelGateway>, &FakeModelGateway),
    script: Script,
) {
    for answer in script {
        answers.script(answer);
    }
    seen.fail(&request_insights(&s.services, &s.alice, file).await);
    let finished = s.run_ai(gateway).await;
    seen.say(&finished);
    seen.fail(&read_insights(&s.services, &s.alice, file).await);
    seen.fail(&request_insights(&s.services, &s.alice, file).await);
}

const ANSWER: &str = r#"{"summary":"It says marker-in-an-answer.","labels":["marker-in-an-answer"],"language":"en"}"#;

/// Every way a job ends, each with the marker in the file and in what the gateway answers.
async fn every_outcome(s: &Stack, seen: &mut Seen, leaky: bool) {
    s.consent().await;
    let answer = || Ok(ANSWER.to_owned());
    let bad = || Ok(format!("Sure! {IN_ANSWER}"));
    let scripts: Vec<(&str, &'static [u8], Script)> = vec![
        ("ok.txt", b"1 marker-in-the-file", vec![answer()]),
        (
            "retried.txt",
            b"2 marker-in-the-file",
            vec![bad(), answer()],
        ),
        ("bad.txt", b"3 marker-in-the-file", vec![bad(), bad()]),
        (
            "down.txt",
            b"4 marker-in-the-file",
            vec![Err(GatewayError::Unreachable)],
        ),
        (
            "refused.txt",
            b"5 marker-in-the-file",
            vec![Err(GatewayError::Refused { status: 400 })],
        ),
        ("binary.txt", b"6 marker-in-the-file \0", vec![]),
        (
            "scan.png",
            b"\x89PNG\r\n\x1a\n marker-in-the-file",
            vec![Ok(IN_ANSWER.to_owned()), answer()],
        ),
    ];
    let mut files = Vec::new();
    for (name, content, script) in scripts {
        let file = s.upload(s.root, name, content).await.unwrap();
        files.push(file.id);
        let answers = Arc::new(FakeModelGateway::default());
        let gateway: Arc<dyn ModelGateway> = if leaky {
            Arc::new(Leaky(answers.clone()))
        } else {
            answers.clone()
        };
        describe(s, seen, file.id, (gateway, &answers), script).await;
    }
    let states = "SELECT count(DISTINCT state) FROM ai_insights";
    assert_eq!(s.number(states).await, 4, "ready, refused, failed, waiting");
}

/// The insights end too: deleted, swept, withdrawn.
async fn end_them(s: &Stack, seen: &mut Seen) {
    let sql = "SELECT id FROM nodes WHERE name = 'ok.txt'";
    let id: uuid::Uuid = sqlx::query_scalar(sql)
        .fetch_one(s.db.pool())
        .await
        .unwrap();
    let ok = NodeId::from_uuid(id);
    seen.fail(&delete_insights(&s.services, &s.alice, ok).await);
    s.clock.advance(Duration::from_hours(2));
    s.sweep_insights().await;
    let admin = s.ai_admin();
    seen.fail(&status(&s.services, &admin).await);
    seen.fail(&withdraw_consent(&s.services, &admin).await);
    s.sweep_insights().await;
}

#[tokio::test]
async fn no_log_job_event_error_or_table_shows_a_file_or_an_answer() {
    let Some(s) = stack().await else { return };
    let mut seen = Seen::default();
    let _guard = seen.logs.capture();
    every_outcome(&s, &mut seen, false).await;
    assert!(!seen.logs.text().is_empty(), "the logs are captured");
    assert_eq!(seen.leaks(&s).await, Vec::<String>::new());
    end_them(&s, &mut seen).await;
    assert_eq!(seen.leaks(&s).await, Vec::<String>::new());
}

/// The control: one log line with an answer is found.
#[tokio::test]
async fn a_logged_answer_would_be_found() {
    let Some(s) = stack().await else { return };
    let mut seen = Seen::default();
    let _guard = seen.logs.capture();
    every_outcome(&s, &mut seen, true).await;
    assert_eq!(seen.leaks(&s).await, ["logs"]);
}

/// The control of the other places: a job's error, an event and an error value.
#[tokio::test]
async fn a_marker_in_a_row_or_an_error_would_be_found() {
    let Some(s) = stack().await else { return };
    let mut seen = Seen::default();
    every_outcome(&s, &mut seen, false).await;
    s.execute(format!(
        "UPDATE jobs SET last_error = 'it said {IN_ANSWER}';
         UPDATE blobs SET wrapped_dek = '{IN_FILE}'::bytea WHERE wrapped_dek IS NOT NULL;"
    ))
    .await;
    seen.say(&IN_ANSWER);
    assert_eq!(seen.leaks(&s).await, ["errors", "blobs", "jobs"]);
}

/// Logs what it was answered, as no code may.
#[derive(Debug)]
struct Leaky(Arc<FakeModelGateway>);

#[async_trait]
impl ModelGateway for Leaky {
    async fn describe(
        &self,
        content: &ModelContent,
        labels: &[LabelName],
        budget: OutputBudget,
    ) -> Result<ModelAnswer<Description>, GatewayError> {
        let answer = self.0.describe(content, labels, budget).await;
        if let Ok(answer) = &answer {
            tracing::debug!(summary = answer.value.summary(), "answered");
        }
        answer
    }

    async fn transcribe(
        &self,
        picture: &ModelPicture,
        budget: OutputBudget,
    ) -> Result<ModelAnswer<Transcript>, GatewayError> {
        self.0.transcribe(picture, budget).await
    }

    async fn embed(&self, batch: &EmbedBatch) -> Result<ModelAnswer<Embeddings>, GatewayError> {
        self.0.embed(batch).await
    }

    async fn probe(&self, operation: ModelOperation) -> Result<TokenUsage, GatewayError> {
        self.0.probe(operation).await
    }
}
