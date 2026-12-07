//! HTTP plumbing shared by the Kubo RPC and the Cluster REST clients (decision C9a): one
//! `reqwest` client per node without proxies or redirects and with a per-call deadline,
//! answers read under a cap, NDJSON answers reduced to their last object in constant memory,
//! and the mapping of failures onto `AppError`.

use std::time::Duration;

use bytes::{Bytes, BytesMut};
use futures::StreamExt;
use reqwest::{Response, StatusCode};
use rustdrive_application::AppError;
use serde::de::DeserializeOwned;

/// The most bytes of a JSON answer read (pin lists, key lists, ids).
pub(crate) const MAX_JSON_BYTES: usize = 1024 * 1024;
/// The longest NDJSON line kept; `add` lines are a name, a CID and a size.
pub(crate) const MAX_LINE_BYTES: usize = 64 * 1024;
/// The most bytes of an NDJSON answer read: a site directory of 10,000 files answers about
/// 1.5 MiB of lines, of which only the last is kept.
pub(crate) const MAX_NDJSON_BYTES: usize = 64 * 1024 * 1024;

/// The client for one operator node: no proxy environment, no redirects, `timeout` per call
/// (the streamed body and the answer included).
pub(crate) fn client(timeout: Duration) -> Result<reqwest::Client, AppError> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .map_err(AppError::internal)
}

/// A base URL without its trailing slash, `http://` or `https://` only.
pub(crate) fn base_url(url: &str) -> Result<String, AppError> {
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(AppError::invalid("an IPFS endpoint must be an http(s) URL"));
    }
    Ok(url.trim_end_matches('/').to_owned())
}

/// The node did not answer: jobs retry.
pub(crate) fn unreachable(err: reqwest::Error) -> AppError {
    AppError::unavailable("the IPFS node could not be reached").with_source(err)
}

/// The node answered something that makes no sense.
pub(crate) fn nonsense(what: &'static str) -> AppError {
    AppError::internal(format!("unexpected answer from the IPFS node: {what}"))
}

/// A failed call: the node's own message (Kubo's `Message`, Cluster's `message`) when it
/// sent one, kept for the logs only.
#[derive(Debug)]
pub(crate) struct NodeError {
    pub status: StatusCode,
    pub message: String,
}

impl NodeError {
    pub fn into_app(self) -> AppError {
        let source = format!("{}: {}", self.status, self.message);
        if self.status.is_server_error() {
            AppError::unavailable("the IPFS node refused the call").with_source(source)
        } else {
            AppError::internal(source)
        }
    }
}

/// Sends a prepared request; a non-success status becomes a [`NodeError`].
pub(crate) async fn send(
    request: reqwest::RequestBuilder,
) -> Result<Result<Response, NodeError>, AppError> {
    let response = request.send().await.map_err(unreachable)?;
    if response.status().is_success() {
        return Ok(Ok(response));
    }
    let status = response.status();
    let body = read_capped(response, MAX_JSON_BYTES)
        .await
        .unwrap_or_default();
    Ok(Err(NodeError {
        status,
        message: error_message(&body),
    }))
}

/// Sends and fails on any non-success status.
pub(crate) async fn send_ok(request: reqwest::RequestBuilder) -> Result<Response, AppError> {
    send(request).await?.map_err(NodeError::into_app)
}

/// The `Message` (Kubo) or `message` (Cluster) of an error body, else the body itself.
fn error_message(body: &[u8]) -> String {
    #[derive(serde::Deserialize)]
    struct Body {
        #[serde(alias = "Message")]
        message: String,
    }
    serde_json::from_slice::<Body>(body).map_or_else(
        |_| String::from_utf8_lossy(body).chars().take(512).collect(),
        |b| b.message,
    )
}

/// Reads the whole body, failing past `cap` bytes.
pub(crate) async fn read_capped(response: Response, cap: usize) -> Result<Bytes, AppError> {
    let mut body = BytesMut::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(unreachable)?;
        if body.len() + chunk.len() > cap {
            return Err(nonsense("the answer is too large"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body.freeze())
}

/// Reads a JSON answer under [`MAX_JSON_BYTES`].
pub(crate) async fn read_json<T: DeserializeOwned>(response: Response) -> Result<T, AppError> {
    let body = read_capped(response, MAX_JSON_BYTES).await?;
    serde_json::from_slice(&body).map_err(|_| nonsense("malformed JSON"))
}

/// Reads an NDJSON answer and decodes its last non-empty line, keeping one line in memory.
pub(crate) async fn read_last_line<T: DeserializeOwned>(response: Response) -> Result<T, AppError> {
    let mut lines = LastLine::default();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        lines.push(&chunk.map_err(unreachable)?)?;
    }
    let last = lines.finish().ok_or_else(|| nonsense("an empty answer"))?;
    serde_json::from_slice(&last).map_err(|_| nonsense("malformed JSON line"))
}

/// Refuses the last `add` event of a wrapped add unless it is the wrapping directory (empty
/// name). The node streams one event per file and directory as each finishes; a node failing
/// midway (its error only in a trailer) ends the body after the last good file, whose CID
/// must not become the root.
pub(crate) fn check_wrapped_root(wrap: bool, last_name: &str) -> Result<(), AppError> {
    if wrap && !last_name.is_empty() {
        return Err(AppError::unavailable(
            "the IPFS node ended the add before the wrapping directory",
        ));
    }
    Ok(())
}

/// The last complete non-empty line of a byte stream, in constant memory.
#[derive(Debug, Default)]
pub(crate) struct LastLine {
    current: Vec<u8>,
    last: Vec<u8>,
    total: usize,
}

impl LastLine {
    pub fn push(&mut self, chunk: &[u8]) -> Result<(), AppError> {
        self.total += chunk.len();
        if self.total > MAX_NDJSON_BYTES {
            return Err(nonsense("the answer is too large"));
        }
        for &byte in chunk {
            if byte == b'\n' {
                self.end_line();
            } else if self.current.len() < MAX_LINE_BYTES {
                self.current.push(byte);
            } else {
                return Err(nonsense("an answer line is too long"));
            }
        }
        Ok(())
    }

    fn end_line(&mut self) {
        if !self.current.iter().all(u8::is_ascii_whitespace) {
            std::mem::swap(&mut self.last, &mut self.current);
        }
        self.current.clear();
    }

    pub fn finish(mut self) -> Option<Vec<u8>> {
        self.end_line();
        (!self.last.is_empty()).then_some(self.last)
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_application::ErrorCode;

    use super::*;

    #[test]
    fn the_last_line_survives_chunk_boundaries() {
        let mut lines = LastLine::default();
        for chunk in [&b"{\"a\":1}\n{\"b\""[..], b":2}\n", b"{\"c\":", b"3}\n\n"] {
            lines.push(chunk).unwrap();
        }
        assert_eq!(lines.finish().unwrap(), b"{\"c\":3}");
        let mut unterminated = LastLine::default();
        unterminated.push(b"{\"a\":1}\n{\"z\":9}").unwrap();
        assert_eq!(unterminated.finish().unwrap(), b"{\"z\":9}");
        assert!(LastLine::default().finish().is_none());
    }

    #[test]
    fn long_lines_and_long_answers_are_refused() {
        let mut lines = LastLine::default();
        let err = lines.push(&vec![b'x'; MAX_LINE_BYTES + 1]).unwrap_err();
        assert_eq!(err.code(), ErrorCode::Internal);
        let mut lines = LastLine::default();
        let line = [b'x'; 1000];
        let mut line = line.to_vec();
        line.push(b'\n');
        let mut sent = 0;
        let refused = loop {
            if let Err(err) = lines.push(&line) {
                break err;
            }
            sent += line.len();
            assert!(sent <= MAX_NDJSON_BYTES, "the cap holds");
        };
        assert_eq!(refused.code(), ErrorCode::Internal);
    }

    #[test]
    fn error_bodies_keep_the_node_message() {
        let kubo = br#"{"Message":"not pinned or pinned indirectly","Code":0,"Type":"error"}"#;
        assert_eq!(error_message(kubo), "not pinned or pinned indirectly");
        let cluster = br#"{"code":404,"message":"pin is not part of the pinset"}"#;
        assert_eq!(error_message(cluster), "pin is not part of the pinset");
        assert_eq!(error_message(b"plain"), "plain");
    }

    #[test]
    fn server_errors_are_retried_and_client_errors_are_not() {
        let err = |status| NodeError {
            status,
            message: "m".into(),
        };
        let code = |status| err(status).into_app().code();
        assert_eq!(
            code(StatusCode::INTERNAL_SERVER_ERROR),
            ErrorCode::Unavailable
        );
        assert_eq!(code(StatusCode::BAD_REQUEST), ErrorCode::Internal);
    }

    #[test]
    fn a_wrapped_add_ending_on_a_file_event_is_refused() {
        let err = check_wrapped_root(true, "index.html").unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unavailable);
        check_wrapped_root(true, "").unwrap();
        check_wrapped_root(false, "index.html").unwrap();
    }

    #[test]
    fn endpoints_are_http_urls() {
        assert_eq!(base_url("http://kubo:5001/").unwrap(), "http://kubo:5001");
        assert!(base_url("ftp://kubo").is_err());
    }
}
