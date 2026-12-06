//! The `rustdrive:hooks/host` interface (decision C16). `read-chunk`, `get-metadata` and
//! `http-fetch` are forwarded to the caller over the connection; `set-metadata`, `add-label`,
//! `add-annotation` and `log` are checked here and collected into the run's report. The hooks
//! role has no socket, file or key of its own: a fetch is performed by the caller, through its
//! egress guard.
//!
//! Every argument a component passes is checked before anything leaves the sandbox
//! ([`Writes`], [`ReadBudget`], [`fetch_request`]); a bad argument is an error string returned
//! to the component, never a trap. A host call traps only when the caller is lost
//! ([`CallerLost`]) or the run's deadline passes while it waits ([`DeadlineExceeded`]).

use std::sync::{Arc, Mutex};
use std::time::Instant;

use bytes::Bytes;
use rustdrive_domain::annotation::MAX_ANNOTATION_BODY_BYTES;
use rustdrive_domain::metadata::MAX_DOC_BYTES;
use rustdrive_domain::{LabelName, MetadataDoc, Namespace};
use rustdrive_hooks_protocol::{
    CallerMessage, FetchRequest, FetchResult, MAX_CHUNK_BYTES, WireAnnotation, WorkerMessage,
};
use serde_json::{Map, Value};
use wasmtime::component::ResourceTable;
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};

use crate::bindings::rustdrive::hooks::{host, types};
use crate::limits::{DeadlineExceeded, Limiter};
use crate::link::BoxLink;
use crate::logs::LogBuffer;

/// Most labels one run may add.
pub const MAX_LABELS: usize = 64;
/// Most annotations one run may add.
pub const MAX_ANNOTATIONS: usize = 32;
/// Largest annotation anchor, as JSON text.
pub const MAX_ANCHOR_BYTES: usize = 4 * 1024;
/// Most bytes of all a run's annotations together, as compact JSON in the report (each counted
/// with [`ANNOTATION_OVERHEAD`]). With the metadata document, the labels, the log and the texts
/// of the report this keeps `Done` within one frame.
pub const MAX_ANNOTATIONS_BYTES: usize = 640 * 1024;
/// What an annotation costs beyond its anchor and body (`{"anchor":,"body":},` is 20 bytes).
pub const ANNOTATION_OVERHEAD: usize = 24;
/// Largest `http-fetch` request body: with the URL and headers it fits one frame.
pub const MAX_FETCH_BODY_BYTES: usize = 512 * 1024;
/// Largest `http-fetch` URL.
pub const MAX_FETCH_URL_BYTES: usize = 8 * 1024;
/// Most `http-fetch` headers.
pub const MAX_FETCH_HEADERS: usize = 100;
/// Most bytes of `http-fetch` headers: names and values, each header counted with
/// [`HEADER_OVERHEAD`].
pub const MAX_FETCH_HEADER_BYTES: usize = 16 * 1024;
/// What a header costs beyond its name and value (`["",""],` is 8 bytes).
pub const HEADER_OVERHEAD: usize = 8;
/// The namespace families a top-level metadata key may not name (`system.labels`,
/// `hook.other`): such a document reads as a write to another namespace, and is refused.
pub const RESERVED_KEY_PREFIXES: [&str; 2] = ["system.", "hook."];

/// The caller went away or broke the protocol during a host call: the run is `crashed`.
#[derive(Debug, thiserror::Error)]
#[error("the caller was lost during a host call: {0}")]
pub struct CallerLost(pub String);

/// The writes a run asks for, checked as they are made.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Writes {
    /// The document for `hook.<name>`; the last `set-metadata` wins.
    pub metadata: Option<Map<String, Value>>,
    pub labels: Vec<String>,
    pub annotations: Vec<WireAnnotation>,
    /// The bytes of `annotations` counted toward [`MAX_ANNOTATIONS_BYTES`].
    pub annotation_bytes: usize,
}

/// Whether `key` names a namespace of a reserved family ([`RESERVED_KEY_PREFIXES`]).
fn reserved_key(key: &str) -> bool {
    RESERVED_KEY_PREFIXES.iter().any(|p| key.starts_with(p)) && Namespace::parse(key).is_ok()
}

impl Writes {
    /// `set-metadata`: a JSON object of at most 64 KiB, for the hook's own `hook.<name>`
    /// namespace. The WIT call names no namespace and the caller applies the document only to
    /// the hook's own one, so keys are the hook's data (`exif.make` is fine); only a top-level
    /// key naming a `system.*` or `hook.*` namespace is refused, as an attempt to write there.
    pub fn set_metadata(&mut self, doc_json: &str) -> Result<(), String> {
        if doc_json.len() > 2 * MAX_DOC_BYTES {
            return Err(format!("the document is larger than {MAX_DOC_BYTES} bytes"));
        }
        let value: Value =
            serde_json::from_str(doc_json).map_err(|e| format!("the document is not JSON: {e}"))?;
        let doc = MetadataDoc::parse(value, MAX_DOC_BYTES).map_err(|e| e.to_string())?;
        if let Some(key) = doc.as_map().keys().find(|k| reserved_key(k)) {
            return Err(format!(
                "a hook writes only its own namespace; `{key}` names another one"
            ));
        }
        let Value::Object(map) = doc.into_value() else {
            unreachable!("a metadata document is an object");
        };
        self.metadata = Some(map);
        Ok(())
    }

    /// `add-label`: a valid label name, at most [`MAX_LABELS`] per run; a repeat is ignored.
    /// Whether the tenant has the label is the caller's check, when it applies the writes.
    pub fn add_label(&mut self, name: &str) -> Result<(), String> {
        let label = LabelName::parse(name).map_err(|e| e.to_string())?;
        let name = label.as_str();
        if self.labels.iter().any(|l| l == name) {
            return Ok(());
        }
        if self.labels.len() == MAX_LABELS {
            return Err(format!("a run adds at most {MAX_LABELS} labels"));
        }
        self.labels.push(name.to_owned());
        Ok(())
    }

    /// `add-annotation`: an anchor and a body, each JSON, at most [`MAX_ANNOTATIONS`] and
    /// [`MAX_ANNOTATIONS_BYTES`] per run.
    pub fn add_annotation(&mut self, anchor_json: &str, body_json: &str) -> Result<(), String> {
        if self.annotations.len() == MAX_ANNOTATIONS {
            return Err(format!("a run adds at most {MAX_ANNOTATIONS} annotations"));
        }
        let anchor = json_of("anchor", anchor_json, MAX_ANCHOR_BYTES)?;
        let body = json_of("body", body_json, MAX_ANNOTATION_BODY_BYTES)?;
        let bytes = self
            .annotation_bytes
            .saturating_add(compact_len(&anchor))
            .saturating_add(compact_len(&body))
            .saturating_add(ANNOTATION_OVERHEAD);
        if bytes > MAX_ANNOTATIONS_BYTES {
            return Err(format!(
                "a run's annotations total at most {MAX_ANNOTATIONS_BYTES} bytes"
            ));
        }
        self.annotation_bytes = bytes;
        self.annotations.push(WireAnnotation { anchor, body });
        Ok(())
    }
}

/// The length of `value` as compact JSON, which can be longer than the text it was parsed from
/// (`1e5` prints as `100000.0`).
fn compact_len(value: &Value) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len())
}

/// `text` as JSON, refused past `max` bytes.
fn json_of(what: &str, text: &str, max: usize) -> Result<Value, String> {
    if text.len() > max {
        return Err(format!("the {what} is larger than {max} bytes"));
    }
    serde_json::from_str(text).map_err(|e| format!("the {what} is not JSON: {e}"))
}

/// The decrypted bytes a run may still read (`hooks.max_read_bytes`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadBudget {
    remaining: u64,
    max: u64,
}

impl ReadBudget {
    pub fn new(max: u64) -> Self {
        Self {
            remaining: max,
            max,
        }
    }

    /// How many bytes to ask the caller for when the component asks for `len`: at most one
    /// frame's chunk and what is left of the budget. `Ok(0)` for an empty read, an error once
    /// the budget is spent.
    pub fn grant(&self, len: u32) -> Result<u32, String> {
        if len == 0 {
            return Ok(0);
        }
        let granted = u64::from(len)
            .min(MAX_CHUNK_BYTES as u64)
            .min(self.remaining);
        if granted == 0 {
            return Err(format!(
                "the run's read limit of {} bytes is reached",
                self.max
            ));
        }
        Ok(u32::try_from(granted).unwrap_or(u32::MAX))
    }

    /// Counts `n` bytes read.
    pub fn consume(&mut self, n: usize) {
        self.remaining = self.remaining.saturating_sub(n as u64);
    }
}

/// The WIT request as a protocol request, if its sizes fit a frame.
pub fn fetch_request(request: types::Request) -> Result<FetchRequest, String> {
    if request.url.len() > MAX_FETCH_URL_BYTES {
        return Err(format!(
            "the URL is longer than {MAX_FETCH_URL_BYTES} bytes"
        ));
    }
    if request.headers.len() > MAX_FETCH_HEADERS {
        return Err(format!("a request has at most {MAX_FETCH_HEADERS} headers"));
    }
    let header_bytes: usize = request
        .headers
        .iter()
        .map(|h| h.name.len() + h.value.len() + HEADER_OVERHEAD)
        .sum();
    if header_bytes > MAX_FETCH_HEADER_BYTES {
        return Err(format!(
            "the headers are larger than {MAX_FETCH_HEADER_BYTES} bytes"
        ));
    }
    let body = request.body.unwrap_or_default();
    if body.len() > MAX_FETCH_BODY_BYTES {
        return Err(format!(
            "the body is larger than {MAX_FETCH_BODY_BYTES} bytes"
        ));
    }
    Ok(FetchRequest {
        method: method_name(request.method).to_owned(),
        url: request.url,
        headers: request
            .headers
            .into_iter()
            .map(|h| (h.name, h.value))
            .collect(),
        body: Bytes::from(body),
    })
}

fn method_name(method: types::Method) -> &'static str {
    match method {
        types::Method::Get => "GET",
        types::Method::Head => "HEAD",
        types::Method::Post => "POST",
        types::Method::Put => "PUT",
        types::Method::Patch => "PATCH",
        types::Method::Delete => "DELETE",
    }
}

/// The store data of one run.
pub struct RunState {
    wasi: WasiCtx,
    table: ResourceTable,
    pub(crate) limiter: Limiter,
    pub(crate) link: BoxLink,
    deadline: Instant,
    reads: ReadBudget,
    pub(crate) writes: Writes,
    pub(crate) logs: Arc<Mutex<LogBuffer>>,
}

impl std::fmt::Debug for RunState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunState")
            .field("reads", &self.reads)
            .field("writes", &self.writes)
            .finish_non_exhaustive()
    }
}

impl RunState {
    pub(crate) fn new(
        link: BoxLink,
        limits: &rustdrive_hooks_protocol::WireLimits,
        deadline: Instant,
    ) -> Self {
        let logs = Arc::new(Mutex::new(LogBuffer::default()));
        Self {
            wasi: crate::wasi::context(&logs),
            table: ResourceTable::new(),
            limiter: Limiter::new(limits.memory_bytes),
            link,
            deadline,
            reads: ReadBudget::new(limits.max_read_bytes),
            writes: Writes::default(),
            logs,
        }
    }

    /// Sends `message` and waits for the caller's answer, until the run's deadline.
    async fn ask(&mut self, message: WorkerMessage) -> wasmtime::Result<CallerMessage> {
        let link = &mut self.link;
        let exchange = async move {
            link.send(message).await?;
            link.recv().await
        };
        let deadline = tokio::time::Instant::from_std(self.deadline);
        match tokio::time::timeout_at(deadline, exchange).await {
            Err(_) => Err(DeadlineExceeded.into()),
            Ok(Err(err)) => Err(CallerLost(err.to_string()).into()),
            Ok(Ok(None)) => Err(CallerLost("the connection closed".into()).into()),
            Ok(Ok(Some(answer))) => Ok(answer),
        }
    }

    fn log_line(&self, level: u8, message: &str) {
        if let Ok(mut logs) = self.logs.lock() {
            logs.push(level, message);
        }
    }
}

fn unexpected(call: &str) -> wasmtime::Error {
    CallerLost(format!("an unexpected answer to {call}")).into()
}

impl WasiView for RunState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl types::Host for RunState {}

impl host::Host for RunState {
    async fn read_chunk(
        &mut self,
        offset: u64,
        len: u32,
    ) -> wasmtime::Result<Result<Vec<u8>, String>> {
        let len = match self.reads.grant(len) {
            Ok(0) => return Ok(Ok(Vec::new())),
            Ok(len) => len,
            Err(err) => return Ok(Err(err)),
        };
        match self.ask(WorkerMessage::ReadChunk { offset, len }).await? {
            CallerMessage::Chunk { data } if data.len() <= len as usize => {
                self.reads.consume(data.len());
                Ok(Ok(data.to_vec()))
            }
            CallerMessage::ChunkError { message } => Ok(Err(message)),
            _ => Err(unexpected("read-chunk")),
        }
    }

    async fn get_metadata(&mut self, namespace: String) -> wasmtime::Result<Option<String>> {
        if Namespace::parse(namespace.as_str()).is_err() {
            return Ok(None);
        }
        match self.ask(WorkerMessage::GetMetadata { namespace }).await? {
            CallerMessage::Metadata { doc } => Ok(doc),
            CallerMessage::MetadataError { message } => {
                self.log_line(3, &format!("get-metadata failed: {message}"));
                Ok(None)
            }
            _ => Err(unexpected("get-metadata")),
        }
    }

    fn set_metadata(&mut self, doc_json: String) -> Result<(), String> {
        self.writes.set_metadata(&doc_json)
    }

    fn add_label(&mut self, name: String) -> Result<(), String> {
        self.writes.add_label(&name)
    }

    fn add_annotation(&mut self, anchor_json: String, body_json: String) -> Result<(), String> {
        self.writes.add_annotation(&anchor_json, &body_json)
    }

    async fn http_fetch(
        &mut self,
        req: types::Request,
    ) -> wasmtime::Result<Result<types::Response, String>> {
        let request = match fetch_request(req) {
            Ok(request) => request,
            Err(err) => return Ok(Err(err)),
        };
        match self.ask(WorkerMessage::HttpFetch { request }).await? {
            CallerMessage::Fetched { result } => Ok(fetched(result)),
            _ => Err(unexpected("http-fetch")),
        }
    }

    fn log(&mut self, level: u8, msg: String) {
        self.log_line(level, &msg);
    }
}

/// The caller's fetch result as the WIT result: a response, or the egress error class.
fn fetched(result: FetchResult) -> Result<types::Response, String> {
    match result {
        FetchResult::Response {
            status,
            headers,
            body,
        } => Ok(types::Response {
            status,
            headers: headers
                .into_iter()
                .map(|(name, value)| types::Header { name, value })
                .collect(),
            body: body.to_vec(),
        }),
        FetchResult::Error { class } => Err(class),
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_hooks_protocol::{MAX_FRAME, WireLog};
    use serde_json::json;

    use super::*;

    #[test]
    fn metadata_is_one_object_in_the_hooks_own_namespace() {
        let mut writes = Writes::default();
        writes.set_metadata(r#"{"pages": 3}"#).unwrap();
        writes
            .set_metadata(r#"{"pages": 4, "Exif.Make": "x"}"#)
            .unwrap();
        let expected = json!({"pages": 4, "Exif.Make": "x"});
        assert_eq!(Value::Object(writes.metadata.clone().unwrap()), expected);

        let foreign = writes.set_metadata(r#"{"system.labels": {}}"#).unwrap_err();
        assert!(foreign.contains("own namespace"), "{foreign}");
        assert!(writes.set_metadata(r#"{"hook.other": 1}"#).is_err());
        assert_eq!(Value::Object(writes.metadata.clone().unwrap()), expected);
        // Other dotted keys are the hook's own data, never another namespace.
        let dotted = json!({"exif.make": "Canon", "pdf.title": "t", "gps.lat": 1.5, "hook": 1});
        writes.set_metadata(&dotted.to_string()).unwrap();
        assert_eq!(Value::Object(writes.metadata.clone().unwrap()), dotted);
        writes.set_metadata(&expected.to_string()).unwrap();
        assert!(writes.set_metadata("[1]").is_err());
        assert!(writes.set_metadata("{").is_err());
        let big = format!(r#"{{"a": "{}"}}"#, "x".repeat(MAX_DOC_BYTES));
        assert!(writes.set_metadata(&big).is_err());
        assert_eq!(Value::Object(writes.metadata.unwrap()), expected, "kept");
    }

    #[test]
    fn labels_are_valid_unique_and_bounded() {
        let mut writes = Writes::default();
        writes.add_label("invoice").unwrap();
        writes.add_label("invoice").unwrap();
        assert_eq!(writes.labels, vec!["invoice"]);
        assert!(writes.add_label("").is_err());
        assert!(writes.add_label(&"x".repeat(65)).is_err());
        for i in 1..MAX_LABELS {
            writes.add_label(&format!("l{i}")).unwrap();
        }
        assert!(writes.add_label("one-too-many").is_err());
    }

    #[test]
    fn annotations_are_json_and_bounded() {
        let mut writes = Writes::default();
        writes
            .add_annotation(r#"{"page": 1}"#, r#"{"text": "t"}"#)
            .unwrap();
        assert_eq!(writes.annotations[0].anchor, json!({"page": 1}));
        assert!(writes.add_annotation("nope", "{}").is_err());
        assert!(writes.add_annotation("{}", "nope").is_err());
        let long = format!("\"{}\"", "x".repeat(MAX_ANCHOR_BYTES));
        assert!(writes.add_annotation(&long, "{}").is_err());
        for _ in 1..MAX_ANNOTATIONS {
            writes.add_annotation("{}", "{}").unwrap();
        }
        assert!(writes.add_annotation("{}", "{}").is_err());
    }

    #[test]
    fn reads_are_capped_per_run_and_per_frame() {
        let mut budget = ReadBudget::new(1000);
        assert_eq!(budget.grant(0), Ok(0));
        assert_eq!(budget.grant(400), Ok(400));
        budget.consume(400);
        assert_eq!(budget.grant(u32::MAX), Ok(600));
        budget.consume(600);
        let spent = budget.grant(1).unwrap_err();
        assert!(spent.contains("1000"), "{spent}");
        let large = ReadBudget::new(u64::MAX);
        assert_eq!(large.grant(u32::MAX), Ok(768 * 1024));
    }

    fn request(url: &str, body: Option<Vec<u8>>) -> types::Request {
        types::Request {
            method: types::Method::Post,
            url: url.into(),
            headers: vec![types::Header {
                name: "x".into(),
                value: "y".into(),
            }],
            body,
        }
    }

    #[test]
    fn fetch_requests_are_bounded_to_fit_a_frame() {
        let ok = fetch_request(request("https://example.com/", Some(b"hi".to_vec()))).unwrap();
        assert_eq!(ok.method, "POST");
        assert_eq!(ok.headers, vec![("x".into(), "y".into())]);
        assert_eq!(ok.body, Bytes::from_static(b"hi"));
        let long_url = "u".repeat(MAX_FETCH_URL_BYTES + 1);
        assert!(fetch_request(request(&long_url, None)).is_err());
        let big = vec![0; MAX_FETCH_BODY_BYTES + 1];
        assert!(fetch_request(request("https://example.com/", Some(big))).is_err());
        let error = fetched(FetchResult::Error {
            class: "private_address".into(),
        });
        assert_eq!(error.unwrap_err(), "private_address");
    }

    /// `n` control characters: each takes six bytes as JSON (`\u0001`).
    fn controls(n: usize) -> String {
        "\u{1}".repeat(n)
    }

    #[test]
    fn empty_fetch_headers_are_bounded_too() {
        let header = || types::Header {
            name: String::new(),
            value: String::new(),
        };
        let mut req = request("https://example.com/", None);
        req.headers = (0..MAX_FETCH_HEADERS).map(|_| header()).collect();
        assert!(fetch_request(req.clone()).is_ok());
        req.headers.push(header());
        let err = fetch_request(req).unwrap_err();
        assert!(err.contains("at most 100 headers"), "{err}");
    }

    #[test]
    fn a_fetch_at_every_cap_fits_one_frame() {
        let value = controls(MAX_FETCH_HEADER_BYTES / MAX_FETCH_HEADERS - HEADER_OVERHEAD - 1);
        let mut req = request(
            &controls(MAX_FETCH_URL_BYTES),
            Some(vec![0xFF; MAX_FETCH_BODY_BYTES]),
        );
        req.headers = (0..MAX_FETCH_HEADERS)
            .map(|_| types::Header {
                name: "n".into(),
                value: value.clone(),
            })
            .collect();
        let request = fetch_request(req).unwrap();
        let frame = serde_json::to_vec(&WorkerMessage::HttpFetch { request }).unwrap();
        assert!(frame.len() <= MAX_FRAME, "{} bytes", frame.len());
    }

    #[test]
    fn annotations_share_one_byte_budget() {
        let mut writes = Writes::default();
        // `1e5` prints as `100000.0`: the budget counts what the report carries.
        let body = format!("[{}1]", "1e5,".repeat(MAX_ANNOTATION_BODY_BYTES / 4 - 1));
        let err = loop {
            if let Err(err) = writes.add_annotation("{}", &body) {
                break err;
            }
        };
        assert!(err.contains("total at most"), "{err}");
        assert!(writes.annotations.len() < MAX_ANNOTATIONS);
        let carried: usize = writes
            .annotations
            .iter()
            .map(|a| compact_len(&a.anchor) + compact_len(&a.body) + ANNOTATION_OVERHEAD)
            .sum();
        assert_eq!(carried, writes.annotation_bytes);
        assert!(carried <= MAX_ANNOTATIONS_BYTES);
    }

    /// Writes and a log that reach every cap of a run.
    fn every_cap() -> (Writes, Vec<WireLog>) {
        let mut writes = Writes::default();
        let doc = json!({ "k": controls((MAX_DOC_BYTES - 16) / 6) });
        writes.set_metadata(&doc.to_string()).unwrap();
        for i in 0..MAX_LABELS {
            writes.add_label(&format!("{i:064}")).unwrap();
        }
        let anchor = serde_json::to_string(&controls(MAX_ANCHOR_BYTES / 6 - 1)).unwrap();
        let body = format!("[{}1]", "1e5,".repeat(MAX_ANNOTATION_BODY_BYTES / 4 - 1));
        while writes.add_annotation(&anchor, &body).is_ok() {}
        while writes.add_annotation(&anchor, "{}").is_ok() {}
        let mut logs = LogBuffer::default();
        for _ in 0..10_000 {
            logs.push(4, &controls(100));
            logs.push(4, "");
        }
        (writes, logs.finish())
    }

    #[test]
    fn a_report_at_every_cap_fits_one_frame() {
        let (writes, logs) = every_cap();
        assert!(writes.metadata.is_some() && writes.labels.len() == MAX_LABELS);
        let text = controls(crate::run::MAX_REPORT_TEXT_BYTES);
        let report = rustdrive_hooks_protocol::WireReport {
            reason: Some(text.clone()),
            metadata: writes.metadata,
            labels: writes.labels,
            annotations: writes.annotations,
            logs,
            fuel: u64::MAX,
            duration_ms: u64::MAX,
            error: Some(text),
            ..rustdrive_hooks_protocol::WireReport::ended(
                rustdrive_hooks_protocol::WireOutcome::LimitExceeded,
            )
        };
        let frame = serde_json::to_vec(&WorkerMessage::Done { report }).unwrap();
        assert!(frame.len() <= MAX_FRAME, "{} bytes", frame.len());
    }
}
