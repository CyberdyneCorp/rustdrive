//! The client echoes `X-Rustdrive-Consistency` (phase 7, decision S7): it sends the greatest
//! token any response gave it, on every later request, from every clone. A stub server hands
//! out tokens and records what it receives.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use rustdrive_client::Client;
use rustdrive_client::types::{PageQuery, headers};

/// The tokens to hand out, one per request (`None`: no header), and the ones received.
#[derive(Default)]
struct Script {
    answers: Vec<Option<&'static str>>,
    received: Vec<Option<String>>,
}

type Shared = Arc<Mutex<Script>>;

async fn drives(State(script): State<Shared>, request: HeaderMap) -> impl IntoResponse {
    let mut script = script.lock().unwrap();
    let sent = request
        .get(headers::CONSISTENCY)
        .map(|v| v.to_str().unwrap().to_owned());
    script.received.push(sent);
    let answer = script.answers.remove(0);
    let mut response = HeaderMap::new();
    if let Some(token) = answer {
        response.insert(headers::CONSISTENCY, HeaderValue::from_static(token));
    }
    (StatusCode::OK, response, r#"{"drives":[]}"#)
}

async fn serve(answers: Vec<Option<&'static str>>) -> (String, Shared) {
    let script: Shared = Arc::new(Mutex::new(Script {
        answers,
        received: Vec::new(),
    }));
    let app = Router::new()
        .route("/v1/drives", get(drives))
        .with_state(script.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), script)
}

#[tokio::test]
async fn sends_back_the_greatest_token_received_from_every_clone() {
    let answers = vec![Some("0/10"), None, Some("0/5"), Some("1/0"), None];
    let (url, script) = serve(answers).await;
    let client = Client::new(&url).unwrap().with_token("t");
    let clone = client.clone();
    let page = PageQuery::default();
    for c in [&client, &clone, &client, &clone, &client] {
        c.list_drives(&page).await.unwrap();
    }
    let received = script.lock().unwrap().received.clone();
    let expected = [None, Some("0/10"), Some("0/10"), Some("0/10"), Some("1/0")];
    assert_eq!(received, expected.map(|t| t.map(str::to_owned)));
    assert_eq!(clone.consistency_token().as_deref(), Some("1/0"));
}

#[tokio::test]
async fn a_server_without_replicas_never_gets_a_token() {
    let (url, script) = serve(vec![None, None]).await;
    let client = Client::new(&url).unwrap();
    client.list_drives(&PageQuery::default()).await.unwrap();
    client.list_drives(&PageQuery::default()).await.unwrap();
    assert_eq!(script.lock().unwrap().received, vec![None, None]);
    assert_eq!(client.consistency_token(), None);
}
