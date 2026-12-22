//! `rustdrive insights` (change `ai-metadata-pipeline`, task 4.5): against the real `/v1` router
//! over the fakes with AI insights on, and against scripted answers for what that router never
//! sends, such as escape sequences. No test reaches a model gateway.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod cli_support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use clap::{CommandFactory, Parser};
use cli_support::{ADMIN, Cli, FRESH_TOKEN, MEMBER, Outcome, Stack};
use rustdrive_application::fakes::FakeModelGateway;
use rustdrive_application::usecases::ai::testing::{ai_job, run_ai_jobs};
use rustdrive_application::usecases::upload::testing::upload_bytes;
use rustdrive_cli::{ClientCommand, Exit};
use rustdrive_client::auth::{FileTokenStore, TokenStore};
use rustdrive_domain::{Access, NodeId};
use serde_json::{Value, json};
use uuid::Uuid;

const LETTER: &str = "drive:/letter.txt";
const SUMMARY: &str = "A letter about an invoice.";

/// Uploads `letter.txt` to the member's drive.
async fn upload_letter(stack: &Stack) -> Uuid {
    let client = stack.member_client();
    let root = NodeId::from_uuid(cli_support::personal_root(&client).await);
    let world = stack.world().unwrap();
    let uploaded = upload_bytes(world, &world.ctx(MEMBER), root, "letter.txt", b"Dear Ann").await;
    uploaded.node.id.as_uuid()
}

/// Answers given in turn, the last one again and again, and the methods they were asked with.
#[derive(Clone)]
struct Script {
    answers: Arc<Mutex<Vec<Answer>>>,
    methods: Arc<Mutex<Vec<Method>>>,
}

#[derive(Clone)]
struct Answer {
    status: u16,
    retry_after: Option<u64>,
    body: Value,
}

impl IntoResponse for Answer {
    fn into_response(self) -> Response {
        let kind = match self.status {
            ..400 => "application/json",
            _ => "application/problem+json",
        };
        let status = StatusCode::from_u16(self.status).unwrap();
        let mut response = (
            status,
            [(header::CONTENT_TYPE, kind)],
            self.body.to_string(),
        )
            .into_response();
        if let Some(seconds) = self.retry_after {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, seconds.into());
        }
        response
    }
}

fn pending(state: &str, retry_after: u64) -> Answer {
    Answer {
        status: 202,
        retry_after: Some(retry_after),
        body: json!({ "state": state }),
    }
}

fn refusal(status: u16, code: &str, retry_after: Option<u64>) -> Answer {
    let body = json!({
        "type": "about:blank", "title": "Refused", "status": status, "code": code,
        "detail": format!("detail of {code}"),
    });
    Answer {
        status,
        retry_after,
        body,
    }
}

fn no_insights(reason: &str, retry_after: Option<u64>) -> Answer {
    let mut answer = refusal(404, "no_insights", retry_after);
    answer.body["reason"] = json!(reason);
    answer
}

/// Insights whose every field was written by an attacker.
fn hostile() -> Answer {
    let evil = "\u{1b}[31mred\u{1b}[0m\u{9b}2J\u{1b}]0;owned\u{7}\u{202e}\u{0}\u{7f}";
    let body = json!({
        "fileId": Uuid::nil(), "versionId": Uuid::nil(),
        "summary": format!("{evil}\r\nlanguage: forged"),
        "language": evil,
        "text": format!("{evil}\nmade: forged\u{1b}]52;c;cm0="),
        "suggestedLabels": [{
            "id": Uuid::nil(), "name": evil, "color": evil, "createdBy": evil,
            "createdAt": "2026-12-22T10:00:00Z",
        }],
        "truncated": false, "outdated": false,
        "models": [evil], "provider": evil, "madeAt": "2026-12-22T10:00:00Z",
    });
    Answer {
        status: 200,
        retry_after: None,
        body,
    }
}

/// The member's CLI on a server that has `letter.txt` and gives `answers` about its insights.
async fn answering(answers: Vec<Answer>) -> (Cli, Script) {
    let script = Script {
        answers: Arc::new(Mutex::new(answers)),
        methods: Arc::default(),
    };
    let served = script.clone();
    let route = any(move |method: Method| async move {
        served.methods.lock().unwrap().push(method);
        let mut answers = served.answers.lock().unwrap();
        if answers.len() > 1 {
            answers.remove(0)
        } else {
            answers[0].clone()
        }
    });
    let stack = Stack::answering(route).await;
    upload_letter(&stack).await;
    (stack.member(), script)
}

impl Script {
    fn methods(&self) -> Vec<Method> {
        self.methods.lock().unwrap().clone()
    }
}

/// No job is queued, and a worker that looks for one sends nothing to the gateway.
async fn assert_nothing_is_sent(stack: &Stack) {
    let services = &stack.world().unwrap().services;
    let gateway = Arc::new(FakeModelGateway::default());
    let finished = run_ai_jobs(services, &ai_job(services, gateway.clone())).await;
    assert_eq!((finished.len(), gateway.requests().len()), (0, 0));
}

fn problem(outcome: &Outcome) -> Value {
    serde_json::from_str(&outcome.err).unwrap_or_else(|e| panic!("{e}: {}", outcome.err))
}

#[tokio::test(flavor = "multi_thread")]
async fn existing_insights_are_printed_marked_as_written_by_ai() {
    let stack = Stack::with_insights().await;
    let id = upload_letter(&stack).await;
    stack.make_insights(id, SUMMARY).await;
    let cli = stack.member();

    let plain = cli.run(&["insights", LETTER]).await;
    let expected = format!(
        "Written by AI: it can be wrong.\nsummary:          {SUMMARY}\nlanguage:         en\n\
         made:             "
    );
    assert!(plain.assert_ok().out.starts_with(&expected), "{plain:?}");
    assert_eq!(plain.err, "");

    let json = cli.run(&["insights", LETTER, "--json"]).await;
    let insights = json.assert_ok().json();
    assert_eq!(insights["summary"], SUMMARY);
    assert_eq!(insights["fileId"], id.to_string());

    let styled = cli.run(&["--color", "always", "insights", LETTER]).await;
    assert!(styled.assert_ok().out.contains(SUMMARY), "{styled:?}");
}

/// Without `--request` the command only reads, whatever the answer.
#[tokio::test(flavor = "multi_thread")]
async fn without_request_nothing_is_asked_for() {
    for answer in [
        refusal(404, "no_insights", None),
        pending("making", 1),
        pending("waiting", 60),
        refusal(404, "ai_off", None),
    ] {
        let (cli, script) = answering(vec![answer]).await;
        let outcome = cli.run(&["insights", LETTER]).await;
        assert_eq!(outcome.exit, Exit::Failure, "{outcome:?}");
        assert_eq!(outcome.out, "");
        assert_eq!(script.methods(), [Method::GET]);
    }
    let stack = Stack::with_insights().await;
    upload_letter(&stack).await;
    let none = stack.member().run(&["insights", LETTER]).await;
    assert_eq!(none.exit, Exit::Failure);
    assert_eq!(
        none.err,
        "rustdrive: the file has no insights; `--request` asks for them, which sends the file to \
         your organization's AI provider\n"
    );
    assert_nothing_is_sent(&stack).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn request_asks_and_waits_for_the_worker() {
    let stack = Stack::with_insights().await;
    upload_letter(&stack).await;
    let services = &stack.world().unwrap().services;
    let gateway = Arc::new(FakeModelGateway::default());
    let answer = json!({"summary": SUMMARY, "labels": [], "language": "en"});
    gateway.script(Ok(answer.to_string()));
    let job = ai_job(services, gateway.clone());
    let worker = async {
        while run_ai_jobs(services, &job).await.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let cli = stack.member();
    let request = ["insights", LETTER, "--request"];
    let (outcome, ()) = tokio::join!(cli.run(&request), worker);
    assert!(outcome.assert_ok().out.contains(SUMMARY), "{outcome:?}");
    assert!(outcome.err.starts_with("asked for"), "{outcome:?}");
    let again = cli.run(&request).await;
    assert_eq!(again.assert_ok().err, "", "they exist: no wait");
    assert_eq!(gateway.requests().len(), 1, "sent once");
}

#[tokio::test(flavor = "multi_thread")]
async fn request_reads_again_and_tells_each_state_once() {
    let answers = vec![
        pending("making", 0),
        pending("making", 1),
        pending("waiting", 1),
        no_insights("bad_answer", Some(3600)),
    ];
    let (cli, script) = answering(answers).await;
    let started = std::time::Instant::now();
    let outcome = cli.run(&["insights", LETTER, "--request"]).await;
    assert!(started.elapsed() >= Duration::from_secs(3), "Retry-After");
    let asked = [Method::POST, Method::GET, Method::GET, Method::GET];
    assert_eq!(script.methods(), asked, "asked once, then only read");
    assert_eq!(outcome.exit, Exit::Failure);
    let lines: Vec<&str> = outcome.err.lines().collect();
    assert_eq!(lines.len(), 3, "{}", outcome.err);
    assert!(lines[0].starts_with("asked for"), "{}", outcome.err);
    assert!(lines[1].contains("does not answer"), "{}", outcome.err);
    assert_eq!(
        lines[2],
        "rustdrive: no insights could be made: the AI gave no usable answer; try again in 60 min"
    );
}

/// A wait longer than the command's own limit: the state, not a hanging command.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_still_pending_is_a_failure_that_names_the_state() {
    let states = [
        ("making", "the insights are still being made"),
        ("waiting", "the AI service does not answer"),
    ];
    for (state, message) in states {
        let (cli, _) = answering(vec![pending(state, 100_000)]).await;
        for args in [
            vec!["insights", LETTER],
            vec!["insights", LETTER, "--request"],
        ] {
            let plain = cli.run(&args).await;
            assert_eq!(plain.exit, Exit::Failure);
            assert_eq!(plain.out, "");
            assert!(plain.err.contains(message), "{}", plain.err);

            let args: Vec<&str> = args.into_iter().chain(["--json"]).collect();
            let json = cli.run(&args).await;
            assert_eq!(json.exit, Exit::Failure);
            assert_eq!(json.json(), json!({ "state": state }));
            let problem = problem(&json);
            assert_eq!(problem["exitCode"], 1);
            assert!(problem["detail"].as_str().unwrap().contains(message));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn refusals_keep_their_exit_code_and_problem() {
    let cases = [
        (refusal(404, "ai_off", None), 1, "not turned on"),
        (refusal(409, "ai_not_allowed", None), 1, "detail of"),
        (refusal(409, "conflict", None), 1, "detail of conflict"),
        (
            refusal(429, "ai_limit", Some(7200)),
            1,
            "detail of ai_limit; try again in 2 h",
        ),
        (
            refusal(429, "rate_limited", Some(30)),
            1,
            "detail of rate_limited; try again in 30 s",
        ),
        (no_insights("no_text", None), 1, "the file has no text"),
        (refusal(403, "forbidden", None), 4, "detail of forbidden"),
        (refusal(410, "content_destroyed", None), 5, "detail of"),
    ];
    for (answer, exit, message) in cases {
        let code = answer.body["code"].clone();
        let (cli, _) = answering(vec![answer]).await;
        let plain = cli.run(&["insights", LETTER, "--request"]).await;
        assert_eq!(plain.exit.code(), exit, "{code}: {}", plain.err);
        assert!(plain.err.contains(message), "{code}: {}", plain.err);
        assert_eq!(plain.out, "");
        let json = cli.run(&["insights", LETTER, "--request", "--json"]).await;
        let problem = problem(&json);
        assert_eq!(
            (&problem["code"], &problem["exitCode"]),
            (&code, &json!(exit))
        );
    }
}

/// Signs `cli` in with a refresh token of an issuer that exchanges it for [`FRESH_TOKEN`].
async fn refreshable(cli: &Cli) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let config = json!({
        "issuer": issuer,
        "token_endpoint": format!("{issuer}/token"),
        "device_authorization_endpoint": format!("{issuer}/device"),
    });
    let tokens = json!({
        "access_token": FRESH_TOKEN, "token_type": "Bearer", "expires_in": 3600,
        "refresh_token": "refresh-2",
    });
    let app = Router::new()
        .route(
            "/.well-known/openid-configuration",
            any(move || async move { Json(config) }),
        )
        .route("/token", any(move || async move { Json(tokens) }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let store = FileTokenStore::new(cli.dir.path().join("tokens.json"));
    let server = cli.server.as_deref().unwrap();
    let mut session = store.load(server).unwrap().unwrap();
    session.issuer = issuer;
    session.tokens.refresh_token = Some("refresh-1".into());
    store.save(&session).unwrap();
}

/// A long wait outlives the access token; the file is not asked about twice for that.
#[tokio::test(flavor = "multi_thread")]
async fn an_access_token_that_expires_during_the_wait_is_refreshed() {
    let expired = || refusal(401, "unauthenticated", None);
    let answers = vec![pending("making", 1), expired(), hostile()];
    let (cli, script) = answering(answers).await;
    refreshable(&cli).await;
    let args = ["insights", LETTER, "--request"];
    cli.run(&args).await.assert_ok();
    assert_eq!(script.methods(), [Method::POST, Method::GET, Method::GET]);

    // A session the server no longer accepts ends the wait.
    let (cli, _) = answering(vec![pending("making", 1), expired()]).await;
    refreshable(&cli).await;
    let ended = cli.run(&args).await;
    assert_eq!(ended.exit, Exit::Unauthenticated, "{}", ended.err);
}

/// The spec's scenario "Not allowed".
#[tokio::test(flavor = "multi_thread")]
async fn a_viewer_who_asks_is_refused_and_nothing_is_sent() {
    let stack = Stack::with_insights().await;
    let world = stack.world().unwrap();
    let (drive, root) = world.shared_drive("Team", ADMIN).await;
    world.authz.grant_drive(MEMBER, drive.id, Access::Read);
    let admin = world.admin_ctx(ADMIN);
    upload_bytes(world, &admin, root.id, "report.txt", b"Q3").await;
    let args = ["insights", "Team:/report.txt", "--request"];
    let refused = stack.member().run(&args).await;
    assert_eq!(refused.exit, Exit::Forbidden, "{}", refused.err);
    assert_eq!(refused.exit.code(), 4);
    assert_nothing_is_sent(&stack).await;
}

fn is_hidden(c: char) -> bool {
    (c.is_control() && c != '\n') || ('\u{202a}'..='\u{202e}').contains(&c)
}

#[tokio::test(flavor = "multi_thread")]
async fn hostile_insights_do_nothing_to_the_terminal() {
    let answer = hostile();
    let sent = answer.body.clone();
    let (cli, _) = answering(vec![answer]).await;

    let plain = cli.run(&["insights", LETTER]).await;
    assert_eq!(
        plain.assert_ok().out,
        "Written by AI: it can be wrong.\n\
         summary:          red language: forged\n\
         language:         red\n\
         suggested labels: red\n\
         made:             2026-12-22T10:00:00Z by red at red\n\
         text:\n  red\n  made: forged\n"
    );

    // Styled output has sequences of its own: colors only.
    let styled = cli.run(&["--color", "always", "insights", LETTER]).await;
    let mut rest = styled.assert_ok().out.clone();
    while let Some(start) = rest.find('\u{1b}') {
        let end = start + rest[start..].find('m').expect("a color");
        let color = &rest[start + 1..end];
        let plain = color.strip_prefix('[').expect("a color");
        assert!(
            plain.chars().all(|c| c.is_ascii_digit() || c == ';'),
            "{color:?}"
        );
        rest.replace_range(start..=end, "");
    }
    assert!(!rest.contains(is_hidden), "{rest:?}");
    assert_eq!(rest, plain.out);

    let json = cli.run(&["insights", LETTER, "--json"]).await;
    assert!(!json.assert_ok().out.contains(is_hidden), "{:?}", json.out);
    assert_eq!(
        json.json(),
        sent,
        "valid JSON that says what the server sent"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hostile_reason_does_nothing_to_the_terminal() {
    let (cli, _) = answering(vec![no_insights("\u{1b}[31mno\u{9b}2J\u{202e}", None)]).await;
    let plain = cli.run(&["insights", LETTER]).await;
    assert_eq!(plain.err, "rustdrive: no insights could be made: no\n");
    let json = cli.run(&["insights", LETTER, "--json"]).await;
    assert!(!json.err.contains(is_hidden), "{:?}", json.err);
    assert_eq!(problem(&json)["reason"], "\u{1b}[31mno\u{9b}2J\u{202e}");
}

#[derive(Debug, Parser)]
struct Argv {
    #[command(subcommand)]
    _command: ClientCommand,
}

#[test]
fn the_help_says_that_request_sends_the_file() {
    let mut argv = Argv::command();
    let insights = argv.find_subcommand_mut("insights").unwrap();
    let help = insights.render_long_help().to_string();
    let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        help.contains("This SENDS THE FILE to the AI provider your organization consented to"),
        "{help}"
    );
    assert!(
        help.contains("Without this option nothing is sent"),
        "{help}"
    );
}
