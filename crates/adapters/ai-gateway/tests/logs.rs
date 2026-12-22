//! Nothing secret reaches a log (AI pipeline AI4, AI16): every line of every crate at the most
//! detailed level, the HTTP stack included, while requests succeed and fail. A test binary of
//! its own, because the subscriber is the process's.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

#[allow(dead_code, reason = "shared with gateway.rs, which uses all of it")]
mod support;

use std::fmt::Write as _;
use std::io::Write;
use std::sync::{Arc, Mutex};

use rustdrive_application::ports::{ModelContent, ModelGateway, OutputBudget};
use serde_json::json;
use support::{KEY, Server, completion, description};
use tracing_subscriber::filter::LevelFilter;

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(line);
        Ok(line.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn neither_key_nor_prompt_nor_answer_nor_error_body_is_logged() {
    let log = Log::default();
    let writer = log.clone();
    tracing_subscriber::fmt()
        .with_max_level(LevelFilter::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .init();

    let quoting = r#"{"error": {"message": "cannot parse 'MARKER-ERROR' of MARKER-PROMPT"}}"#;
    let odd = completion(&json!("MARKER-ANSWER is not JSON"), "stop");
    let servers = [
        Server::fixed(200, &[], completion(&description(), "stop")).await,
        Server::fixed(200, &[], odd).await,
        Server::fixed(400, &[], quoting.to_owned()).await,
        Server::fixed(401, &[], quoting.to_owned()).await,
        Server::fixed(500, &[], quoting.to_owned()).await,
    ];
    let content = ModelContent::Text("MARKER-PROMPT".into());
    let mut errors = String::new();
    for server in &servers {
        let gateway = server.gateway();
        let answer = gateway.describe(&content, &[], OutputBudget::Normal).await;
        let _ = write!(errors, "{gateway:?} {answer:?} ");
        if let Err(err) = answer {
            errors += &err.to_string();
        }
        let sent = server.received()[0].body.to_string();
        assert!(sent.contains("MARKER-PROMPT"), "the marker was sent");
    }

    let logged = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    // The capture works: the adapter's own lines and the HTTP stack's are there.
    assert!(logged.contains("a request to the model gateway failed"));
    assert!(logged.contains("class=\"key_refused\""), "{logged}");
    assert!(logged.contains("TRACE") && logged.contains("hyper"));
    for (name, output) in [("log", &logged), ("errors", &errors)] {
        for secret in [KEY, "MARKER", "An invoice."] {
            assert!(!output.contains(secret), "{secret} in the {name}: {output}");
        }
    }
}
