//! The adapter against a local server (AI pipeline task 1.2): what is sent, and every way in
//! which a gateway can fail to answer.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::time::{Duration, Instant};

use axum::body::Body;
use bytes::Bytes;
use futures::StreamExt;
use rustdrive_ai_gateway::{
    HttpModelGateway, MAX_CHAT_ANSWER_BYTES, MAX_EMBED_ANSWER_BYTES, SettingsError,
};
use rustdrive_application::ports::model_gateway::MAX_EMBED_BATCH;
use rustdrive_application::ports::{
    EmbedBatch, Embeddings, GatewayError, ModelContent, ModelGateway, ModelOperation, ModelPicture,
    OutputBudget, TokenUsage,
};
use rustdrive_domain::{AnswerProblem, LabelName};
use serde_json::{Value, json};
use support::{KEY, Server, completion, description, response, settings};

const USAGE: TokenUsage = TokenUsage {
    input: 40,
    output: 9,
};

fn text() -> ModelContent {
    ModelContent::Text("Invoice 12, total 30.00".into())
}

fn picture() -> ModelPicture {
    ModelPicture(Bytes::from_static(b"\xFF\xD8\xFF"))
}

fn labels() -> Vec<LabelName> {
    vec![LabelName::parse("finance").unwrap()]
}

async fn describe(gateway: &HttpModelGateway) -> Result<TokenUsage, GatewayError> {
    let answer = gateway
        .describe(&text(), &labels(), OutputBudget::Normal)
        .await;
    answer.map(|answer| answer.usage)
}

fn bad(problem: AnswerProblem, usage: TokenUsage) -> GatewayError {
    GatewayError::BadAnswer { problem, usage }
}

#[tokio::test]
async fn a_text_is_described_by_the_chat_model() {
    let server = Server::fixed(200, &[], completion(&description(), "stop")).await;
    let answer = server
        .gateway()
        .describe(&text(), &labels(), OutputBudget::Normal)
        .await
        .unwrap();
    assert_eq!(answer.value.summary(), "An invoice.");
    assert_eq!(answer.value.labels(), labels());
    assert_eq!((answer.usage, answer.model.as_str()), (USAGE, "chat-model"));
    let [request] = &server.received()[..] else {
        panic!("one request")
    };
    assert_eq!(request.path, "/v1/chat/completions");
    assert_eq!(request.headers["authorization"], format!("Bearer {KEY}"));
    assert_eq!(request.body["model"], "chat-model");
    assert_eq!(
        request.body["messages"][1]["content"],
        "Invoice 12, total 30.00"
    );
    for absent in ["tools", "tool_choice", "user", "metadata"] {
        assert!(request.body.get(absent).is_none(), "{absent}");
    }
}

#[tokio::test]
async fn a_picture_goes_to_the_vision_and_the_ocr_model() {
    let server = Server::fixed(200, &[], completion(&description(), "stop")).await;
    let gateway = server.gateway();
    let content = ModelContent::Picture(picture());
    let described = gateway
        .describe(&content, &labels(), OutputBudget::Normal)
        .await
        .unwrap();
    assert_eq!(described.model, "vision-model");
    let read = gateway
        .transcribe(&picture(), OutputBudget::Larger)
        .await
        .unwrap();
    assert_eq!(read.model, "ocr-model");
    let models: Vec<Value> = server
        .received()
        .iter()
        .map(|r| r.body["model"].clone())
        .collect();
    assert_eq!(models, ["vision-model", "ocr-model"]);
}

#[tokio::test]
async fn texts_are_embedded_in_one_request() {
    let data = json!([{"index": 1, "embedding": [3.0]}, {"index": 0, "embedding": [1.0]}]);
    let body = json!({"data": data, "usage": {"prompt_tokens": 5}}).to_string();
    let server = Server::fixed(200, &[], body).await;
    let batch = EmbedBatch::new(vec!["a".into(), "b".into()]).unwrap();
    let answer = server.gateway().embed(&batch).await.unwrap();
    assert_eq!(answer.value, Embeddings(vec![vec![1.0], vec![3.0]]));
    let [request] = &server.received()[..] else {
        panic!("one request")
    };
    assert_eq!(request.path, "/v1/embeddings");
    assert_eq!(request.body["input"], json!(["a", "b"]));

    let mut without = settings(&server.base, Duration::from_secs(60));
    without.models.embeddings = None;
    let gateway = HttpModelGateway::new(&without).unwrap();
    assert_eq!(
        gateway.embed(&batch).await.unwrap_err(),
        GatewayError::NotConfigured(ModelOperation::Embed)
    );
    assert_eq!(server.received().len(), 1, "nothing was sent");
}

/// The largest batch the gateway's documentation describes: 64 vectors of 4,096 numbers.
#[tokio::test]
async fn a_full_batch_of_embeddings_fits_the_cap() {
    let vector = vec![-0.012_345_678_f32; 4096];
    let data: Vec<Value> = (0..MAX_EMBED_BATCH)
        .map(|index| json!({"object": "embedding", "index": index, "embedding": vector}))
        .collect();
    let body = json!({"data": data}).to_string();
    assert!(body.len() > MAX_CHAT_ANSWER_BYTES && body.len() < MAX_EMBED_ANSWER_BYTES);
    let server = Server::fixed(200, &[], body).await;
    let batch = EmbedBatch::new(vec!["a".to_owned(); MAX_EMBED_BATCH]).unwrap();
    let Embeddings(vectors) = server.gateway().embed(&batch).await.unwrap().value;
    assert_eq!(vectors.len(), MAX_EMBED_BATCH);
}

#[tokio::test]
async fn plain_http_is_refused_unless_allowed() {
    let server = Server::fixed(200, &[], completion(&description(), "stop")).await;
    let mut settings = settings(&server.base, Duration::from_secs(60));
    assert!(HttpModelGateway::new(&settings).is_ok());
    settings.allow_http = false;
    let refused = HttpModelGateway::new(&settings).unwrap_err();
    assert_eq!(refused, SettingsError::PlainHttp);
    settings.base_url = "https://models.example/v1".into();
    settings.api_key = "".into();
    assert_eq!(
        HttpModelGateway::new(&settings).unwrap_err(),
        SettingsError::Key
    );
    assert!(server.received().is_empty());
}

#[tokio::test]
async fn redirects_are_not_followed() {
    let elsewhere = Server::fixed(200, &[], completion(&description(), "stop")).await;
    let target = format!("{}/chat/completions", elsewhere.base);
    for status in [301, 302, 307, 308] {
        let target = target.clone();
        let server = Server::start(move || {
            response(status, &[("location", target.as_str())], Body::empty())
        })
        .await;
        let err = describe(&server.gateway()).await.unwrap_err();
        assert_eq!(err, GatewayError::Refused { status });
        assert_eq!(server.received().len(), 1);
    }
    assert!(elsewhere.received().is_empty());
}

type Headers = &'static [(&'static str, &'static str)];

const PROXY_CHILD: &str = "child_describes_with_proxy_variables_set";
const PROXY_CHILD_BASE: &str = "RUSTDRIVE_TEST_GATEWAY_BASE";

#[tokio::test]
async fn proxy_variables_are_ignored() {
    let proxy = Server::fixed(200, &[], completion(&description(), "stop")).await;
    let server = Server::fixed(200, &[], completion(&description(), "stop")).await;
    let proxy_url = proxy.base.trim_end_matches("/v1").to_owned();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .args([PROXY_CHILD, "--exact", "--ignored", "--test-threads=1"])
        .env(PROXY_CHILD_BASE, &server.base)
        .env_remove("NO_PROXY")
        .env_remove("no_proxy");
    for name in [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        child.env(name, &proxy_url);
    }
    let output = tokio::task::spawn_blocking(move || child.output().unwrap())
        .await
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("1 passed"), "the child test ran: {stdout}");
    assert_eq!(server.received().len(), 1);
    assert!(proxy.received().is_empty());
}

#[tokio::test]
#[ignore = "run by proxy_variables_are_ignored in a child process"]
async fn child_describes_with_proxy_variables_set() {
    assert!(std::env::var_os("HTTP_PROXY").is_some());
    let base = std::env::var(PROXY_CHILD_BASE).unwrap();
    let gateway = HttpModelGateway::new(&settings(&base, Duration::from_secs(60))).unwrap();
    describe(&gateway).await.unwrap();
}

#[tokio::test]
async fn an_oversized_answer_is_cut_short() {
    let endless = || {
        let chunk = Bytes::from(vec![b' '; 64 * 1024]);
        let chunks = futures::stream::repeat(chunk).map(Ok::<_, std::io::Error>);
        response(200, &[], Body::from_stream(chunks))
    };
    let server = Server::start(endless).await;
    let too_large = bad(AnswerProblem::TooLarge, TokenUsage::default());
    assert_eq!(describe(&server.gateway()).await, Err(too_large));
    let batch = EmbedBatch::new(vec!["a".into()]).unwrap();
    assert_eq!(server.gateway().embed(&batch).await.unwrap_err(), too_large);
}

#[tokio::test]
async fn a_stall_ends_at_the_deadline() {
    let timeout = Duration::from_millis(500);
    // Before the headers: a listener that accepts and says nothing.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", silent.local_addr().unwrap());
    let gateway = HttpModelGateway::new(&settings(&base, timeout)).unwrap();
    let started = Instant::now();
    assert_eq!(describe(&gateway).await, Err(GatewayError::TimedOut));
    assert!(started.elapsed() >= timeout);
    // In the middle of the answer.
    let stalling = || {
        let start = futures::stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(b"{"))]);
        let body = start.chain(futures::stream::pending());
        response(200, &[], Body::from_stream(body))
    };
    let server = Server::start(stalling).await;
    let gateway = server.gateway_within(timeout);
    assert_eq!(describe(&gateway).await, Err(GatewayError::TimedOut));
}

#[tokio::test]
async fn an_unreachable_or_breaking_gateway_is_an_outage() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    drop(listener);
    let gateway = HttpModelGateway::new(&settings(&base, Duration::from_secs(60))).unwrap();
    assert_eq!(describe(&gateway).await, Err(GatewayError::Unreachable));
    let breaking = || {
        let parts = [
            Ok(Bytes::from_static(b"{")),
            Err(std::io::Error::other("gone")),
        ];
        response(200, &[], Body::from_stream(futures::stream::iter(parts)))
    };
    let server = Server::start(breaking).await;
    assert_eq!(
        describe(&server.gateway()).await,
        Err(GatewayError::Unreachable)
    );
}

#[tokio::test]
async fn statuses_become_classes() {
    let unavailable = |status, seconds: Option<u64>| GatewayError::Unavailable {
        status,
        retry_after: seconds.map(Duration::from_secs),
    };
    let cases: [(u16, Headers, GatewayError); 8] = [
        (401, &[], GatewayError::KeyRefused { status: 401 }),
        (403, &[], GatewayError::KeyRefused { status: 403 }),
        (429, &[("retry-after", "17")], unavailable(429, Some(17))),
        (429, &[], unavailable(429, None)),
        (500, &[], unavailable(500, None)),
        (503, &[("retry-after", "3")], unavailable(503, Some(3))),
        (400, &[], GatewayError::Refused { status: 400 }),
        (404, &[], GatewayError::Refused { status: 404 }),
    ];
    for (status, headers, expected) in cases {
        let server = Server::fixed(status, headers, completion(&description(), "stop")).await;
        assert_eq!(describe(&server.gateway()).await, Err(expected));
        assert_eq!(server.received().len(), 1, "{status}: no retry of its own");
    }
}

#[tokio::test]
async fn empty_cut_off_and_wrong_answers_are_bad_answers() {
    let cases = [
        (completion(&json!(""), "stop"), AnswerProblem::Empty, USAGE),
        (
            completion(&json!(null), "stop"),
            AnswerProblem::Empty,
            USAGE,
        ),
        (
            completion(&json!(""), "length"),
            AnswerProblem::CutOff,
            USAGE,
        ),
        (
            completion(&json!("{\"summary\": \"An inv"), "length"),
            AnswerProblem::CutOff,
            USAGE,
        ),
        (
            completion(&json!("An invoice."), "stop"),
            AnswerProblem::Invalid,
            USAGE,
        ),
        (
            "<html>".to_owned(),
            AnswerProblem::Invalid,
            TokenUsage::default(),
        ),
    ];
    for (body, problem, usage) in cases {
        let server = Server::fixed(200, &[], body.clone()).await;
        let err = describe(&server.gateway()).await.unwrap_err();
        assert_eq!(err, bad(problem, usage), "{body}");
    }
}

#[tokio::test]
async fn probes_send_the_built_in_samples_only() {
    let server = Server::fixed(200, &[], completion(&description(), "stop")).await;
    let gateway = server.gateway();
    for operation in [
        ModelOperation::DescribeText,
        ModelOperation::DescribePicture,
        ModelOperation::Transcribe,
    ] {
        assert_eq!(gateway.probe(operation).await, Ok(USAGE), "{operation}");
    }
    let embeddings = json!({"data": [{"index": 0, "embedding": [1.0]}]}).to_string();
    let embedder = Server::fixed(200, &[], embeddings).await;
    let usage = embedder.gateway().probe(ModelOperation::Embed).await;
    assert_eq!(usage, Ok(TokenUsage::default()));
    let requests = server.received();
    let sample = "Rustdrive connection test. This sentence is not from a file.";
    assert_eq!(requests[0].body["messages"][1]["content"], sample);
    assert_eq!(embedder.received()[0].body["input"], json!([sample]));
    let refusing = Server::fixed(401, &[], String::new()).await;
    assert_eq!(
        refusing.gateway().probe(ModelOperation::Transcribe).await,
        Err(GatewayError::KeyRefused { status: 401 })
    );
}
