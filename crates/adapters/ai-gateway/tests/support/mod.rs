//! A local stand-in for the gateway: it answers every request the same way and remembers what
//! it was sent.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::HeaderMap;
use axum::response::Response;
use rustdrive_ai_gateway::{GatewaySettings, HttpModelGateway, ModelNames};
use serde_json::{Value, json};

pub const KEY: &str = "sk-the-secret-key";

/// One request as it arrived.
#[derive(Debug, Clone)]
pub struct Received {
    pub path: String,
    pub headers: HeaderMap,
    pub body: Value,
}

pub struct Server {
    /// `http://127.0.0.1:port/v1`.
    pub base: String,
    received: Arc<Mutex<Vec<Received>>>,
}

impl Server {
    /// Answers every request with what `answer` makes.
    pub async fn start(answer: impl Fn() -> Response + Clone + Send + Sync + 'static) -> Self {
        let received = Arc::new(Mutex::new(Vec::new()));
        let log = received.clone();
        let app = Router::new().fallback(move |request: Request| {
            let (log, answer) = (log.clone(), answer.clone());
            async move {
                let (parts, body) = request.into_parts();
                let body = to_bytes(body, 64 << 20).await.unwrap();
                log.lock().unwrap().push(Received {
                    path: parts.uri.path().to_owned(),
                    headers: parts.headers,
                    body: serde_json::from_slice(&body).unwrap_or(Value::Null),
                });
                answer()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { base, received }
    }

    /// Answers with `status`, `headers` and `body`.
    pub async fn fixed(status: u16, headers: &'static [(&str, &str)], body: String) -> Self {
        Self::start(move || response(status, headers, Body::from(body.clone()))).await
    }

    pub fn received(&self) -> Vec<Received> {
        self.received.lock().unwrap().clone()
    }

    pub fn gateway(&self) -> HttpModelGateway {
        self.gateway_within(Duration::from_secs(60))
    }

    pub fn gateway_within(&self, timeout: Duration) -> HttpModelGateway {
        HttpModelGateway::new(&settings(&self.base, timeout)).unwrap()
    }
}

pub fn response(status: u16, headers: &[(&str, &str)], body: Body) -> Response {
    let mut response = Response::builder().status(status);
    for (name, value) in headers {
        response = response.header(*name, *value);
    }
    response.body(body).unwrap()
}

pub fn settings(base: &str, timeout: Duration) -> GatewaySettings {
    GatewaySettings {
        base_url: base.to_owned(),
        api_key: KEY.into(),
        allow_http: true,
        models: ModelNames {
            chat: "chat-model".into(),
            vision: "vision-model".into(),
            ocr: "ocr-model".into(),
            embeddings: Some("embed-model".into()),
        },
        timeout,
    }
}

/// A chat answer whose model wrote `content` and ended with `finish`.
pub fn completion(content: &Value, finish: &str) -> String {
    json!({
        "choices": [{"message": {"role": "assistant", "content": content}, "finish_reason": finish}],
        "usage": {"prompt_tokens": 40, "completion_tokens": 9},
    })
    .to_string()
}

/// A good description, as the model writes it.
pub fn description() -> Value {
    json!(json!({"summary": "An invoice.", "labels": ["finance"], "language": "en"}).to_string())
}
