//! A scripted in-process server for the wire tests: it records each request and replays canned
//! answers in order.
#![allow(
    dead_code,
    reason = "not every test binary that includes this module uses all of it"
)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method};
use axum::response::Response;
use rustdrive_client::Client;

#[derive(Debug, Clone)]
pub struct Seen {
    pub method: Method,
    pub uri: String,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl Seen {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|v| v.to_str().unwrap())
    }
}

#[derive(Debug, Clone, Default)]
pub struct Script {
    seen: Arc<Mutex<Vec<Seen>>>,
    answers: Arc<Mutex<VecDeque<Response>>>,
}

impl Script {
    pub fn answer(&self, response: Response) -> &Self {
        self.answers.lock().unwrap().push_back(response);
        self
    }

    pub fn seen(&self) -> Vec<Seen> {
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
pub async fn serve() -> (Script, String) {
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
pub async fn scripted() -> (Script, Client) {
    let (script, base) = serve().await;
    (script, Client::new(&base).unwrap().with_token("tok"))
}

pub fn answer(status: u16, headers: &[(&str, &str)], body: impl Into<Body>) -> Response {
    let mut builder = Response::builder().status(status);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder.body(body.into()).unwrap()
}

pub fn json_answer(status: u16, value: &serde_json::Value) -> Response {
    answer(
        status,
        &[("content-type", "application/json")],
        value.to_string(),
    )
}
