//! The messages, both directions. JSON, tagged by `type` in `snake_case`.

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Caller to hooks role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CallerMessage {
    /// First message of every connection.
    Hello { version: u32, token: String },
    /// Validate a component of `size` bytes, sent next as `ComponentPart`s.
    Validate { size: u64 },
    /// Run a stored component, identified by its SHA-256 (the hooks role's cache key).
    Run {
        sha256: String,
        trigger: WireTrigger,
        file: WireFile,
        limits: WireLimits,
        /// The caller's W3C trace context (phase 7, S13), so the run joins the caller's trace.
        /// Optional both ways: an older caller sends none and an older hooks role ignores it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        traceparent: Option<String>,
    },
    /// The component's bytes, after `NeedComponent`: `size` bytes in `ComponentPart`s.
    Component { size: u64 },
    /// One piece of a component (at most [`crate::MAX_CHUNK_BYTES`]).
    ComponentPart {
        #[serde(with = "base64_bytes")]
        data: Bytes,
    },
    /// The answer to `ReadChunk`: fewer bytes at the end of the file, none past it.
    Chunk {
        #[serde(with = "base64_bytes")]
        data: Bytes,
    },
    /// `ReadChunk` failed; `message` is returned to the component.
    ChunkError { message: String },
    /// The answer to `GetMetadata`: the document as JSON text, if any.
    Metadata { doc: Option<String> },
    /// `GetMetadata` failed; `message` is returned to the component.
    MetadataError { message: String },
    /// The answer to `HttpFetch`.
    Fetched { result: FetchResult },
}

/// Hooks role to caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkerMessage {
    /// The hello was refused (bad token or version); the connection closes.
    Refused { reason: String },
    /// The component is not cached: send `Component` and its parts.
    NeedComponent,
    /// The component calls `read-chunk`.
    ReadChunk { offset: u64, len: u32 },
    /// The component calls `get-metadata`.
    GetMetadata { namespace: String },
    /// The component calls `http-fetch`; the caller sends it through its egress guard.
    HttpFetch { request: FetchRequest },
    /// A line the component logged (also WASI stdout and stderr).
    Log { level: u8, message: String },
    /// The run ended.
    Done { report: WireReport },
    /// The component implements `world` of `rustdrive:hooks@version`.
    Validated { world: String, version: String },
    /// The component does not implement a supported world.
    Invalid { mismatch: String },
}

/// When a run happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireTrigger {
    PreCommit,
    PostCommit,
    Test,
}

/// The WIT `file-info` record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireFile {
    pub node_id: String,
    pub version_id: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
    pub path: String,
}

/// The limits of one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireLimits {
    pub fuel: u64,
    pub memory_bytes: u64,
    pub budget_ms: u64,
    pub max_read_bytes: u64,
}

/// An `http-fetch` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    #[serde(with = "base64_bytes")]
    pub body: Bytes,
}

/// What an `http-fetch` got: a response, or the egress error class (`private_address`,
/// `not_allowlisted`, `timeout`, ...), never a resolved address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FetchResult {
    Response {
        status: u16,
        headers: Vec<(String, String)>,
        #[serde(with = "base64_bytes")]
        body: Bytes,
    },
    Error {
        class: String,
    },
}

/// How a run ended (the domain's `RunOutcome`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireOutcome {
    Accepted,
    Rejected,
    Completed,
    Failed,
    Trapped,
    Timeout,
    LimitExceeded,
    Crashed,
}

/// An annotation a run asks to add.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireAnnotation {
    pub anchor: Value,
    pub body: Value,
}

/// A logged line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireLog {
    pub level: u8,
    pub message: String,
}

/// The end of a run: its outcome and the writes it asks for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireReport {
    pub outcome: WireOutcome,
    pub reason: Option<String>,
    pub metadata: Option<Map<String, Value>>,
    pub labels: Vec<String>,
    pub annotations: Vec<WireAnnotation>,
    pub logs: Vec<WireLog>,
    pub fuel: u64,
    pub duration_ms: u64,
    pub error: Option<String>,
}

impl WireReport {
    /// A run that ended with `outcome`, wrote nothing and used nothing.
    pub fn ended(outcome: WireOutcome) -> Self {
        Self {
            outcome,
            reason: None,
            metadata: None,
            labels: Vec::new(),
            annotations: Vec::new(),
            logs: Vec::new(),
            fuel: 0,
            duration_ms: 0,
            error: None,
        }
    }
}

/// `Bytes` as standard base64 text.
mod base64_bytes {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use bytes::Bytes;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(data: &Bytes, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(data))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Bytes, D::Error> {
        let text = <&str>::deserialize(d)?;
        STANDARD
            .decode(text)
            .map(Bytes::from)
            .map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_tagged_by_type_in_snake_case() {
        let hello = CallerMessage::Hello {
            version: 1,
            token: "t".into(),
        };
        let json = serde_json::to_value(&hello).unwrap();
        assert_eq!(json["type"], "hello");
        let need = serde_json::to_value(WorkerMessage::NeedComponent).unwrap();
        assert_eq!(need, serde_json::json!({ "type": "need_component" }));
        let chunk = CallerMessage::Chunk {
            data: Bytes::from_static(b"hi"),
        };
        assert_eq!(serde_json::to_value(&chunk).unwrap()["data"], "aGk=");
        let outcome = serde_json::to_value(WireOutcome::LimitExceeded).unwrap();
        assert_eq!(outcome, "limit_exceeded");
    }

    #[test]
    fn a_report_and_a_fetch_round_trip() {
        let report = WorkerMessage::Done {
            report: WireReport {
                labels: vec!["invoice".into()],
                metadata: Some(Map::from_iter([("pages".into(), Value::from(3))])),
                ..WireReport::ended(WireOutcome::Completed)
            },
        };
        let text = serde_json::to_string(&report).unwrap();
        assert_eq!(
            serde_json::from_str::<WorkerMessage>(&text).unwrap(),
            report
        );
        let fetched = CallerMessage::Fetched {
            result: FetchResult::Error {
                class: "private_address".into(),
            },
        };
        let text = serde_json::to_string(&fetched).unwrap();
        assert_eq!(
            serde_json::from_str::<CallerMessage>(&text).unwrap(),
            fetched
        );
    }

    fn run(traceparent: Option<&str>) -> CallerMessage {
        CallerMessage::Run {
            sha256: "ab".repeat(32),
            trigger: WireTrigger::PostCommit,
            file: WireFile {
                node_id: "n".into(),
                version_id: "v".into(),
                name: "a.txt".into(),
                mime: "text/plain".into(),
                size: 1,
                path: "/a.txt".into(),
            },
            limits: WireLimits {
                fuel: 1,
                memory_bytes: 1,
                budget_ms: 1,
                max_read_bytes: 1,
            },
            traceparent: traceparent.map(str::to_owned),
        }
    }

    #[test]
    fn the_run_traceparent_is_optional_both_ways() {
        let tp = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
        let with = serde_json::to_value(run(Some(tp))).unwrap();
        assert_eq!(with["traceparent"], tp);
        let text = with.to_string();
        assert_eq!(
            serde_json::from_str::<CallerMessage>(&text).unwrap(),
            run(Some(tp))
        );
        // A caller without trace context sends the frame of protocol version 1 unchanged.
        let mut without = serde_json::to_value(run(None)).unwrap();
        assert!(without.get("traceparent").is_none(), "{without}");
        let text = without.to_string();
        assert_eq!(
            serde_json::from_str::<CallerMessage>(&text).unwrap(),
            run(None)
        );
        // A hooks role reading an older frame, or a field it does not know, still parses it.
        without["unknown"] = serde_json::json!(1);
        assert!(serde_json::from_value::<CallerMessage>(without).is_ok());
    }

    #[test]
    fn bad_base64_is_refused() {
        let text = r#"{"type":"chunk","data":"not base64!"}"#;
        assert!(serde_json::from_str::<CallerMessage>(text).is_err());
    }
}
