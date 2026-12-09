//! A scripted caller for the runtime tests: it speaks the protocol to an in-process
//! connection of the hooks role and answers its host calls from a [`Script`].

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code"
)]

use std::path::PathBuf;
use std::sync::Arc;

use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use rustdrive_hooks_protocol::{
    CallerMessage, FetchRequest, FetchResult, MAX_FRAME, PROTOCOL_VERSION, WireFile, WireLimits,
    WireReport, WireTrigger, WorkerMessage, caller, parts,
};
use rustdrive_hooks_wasmtime::runtime::sha256_hex;
use rustdrive_hooks_wasmtime::server::{DEFAULT_CEILINGS, connection};
use rustdrive_hooks_wasmtime::{Runtime, ServerSettings};

pub const TOKEN: &str = "a-token-of-at-least-thirty-two-bytes";

/// The component built from `tests/fixtures/<name>/`, read from `RUSTDRIVE_HOOK_FIXTURES`.
/// Without the variable the test is skipped (`None`); with it, a missing fixture fails.
pub fn fixture(name: &str) -> Option<Bytes> {
    let Some(dir) = std::env::var_os("RUSTDRIVE_HOOK_FIXTURES") else {
        eprintln!("skipped: RUSTDRIVE_HOOK_FIXTURES is not set (scripts/build_hooks.sh)");
        return None;
    };
    let path = PathBuf::from(dir).join(format!("{name}.wasm"));
    let wasm = std::fs::read(&path)
        .unwrap_or_else(|e| panic!("fixture {} is missing: {e}", path.display()));
    Some(Bytes::from(wasm))
}

pub fn settings() -> Arc<ServerSettings> {
    Arc::new(ServerSettings::new(TOKEN))
}

pub fn runtime() -> Arc<Runtime> {
    Arc::new(Runtime::new(8).unwrap())
}

/// Limits for a pre-commit run: the defaults with a 2 s budget.
pub fn pre_commit_limits() -> WireLimits {
    WireLimits {
        budget_ms: 2000,
        ..DEFAULT_CEILINGS
    }
}

/// How the caller answers host calls.
#[derive(Debug, Clone)]
pub struct Script {
    /// The file's decrypted bytes, served by `ReadChunk`.
    pub content: Bytes,
    /// The answer to every `GetMetadata`.
    pub metadata: Option<String>,
    /// The answer to every `HttpFetch`.
    pub fetch: FetchResult,
    /// Never answer a host call.
    pub silent: bool,
    /// Close the connection at the first host call.
    pub vanish: bool,
}

impl Default for Script {
    fn default() -> Self {
        Self {
            content: Bytes::new(),
            metadata: None,
            fetch: FetchResult::Error {
                class: "private_address".into(),
            },
            silent: false,
            vanish: false,
        }
    }
}

/// What the caller saw.
#[derive(Debug)]
pub struct Seen {
    /// `Done`'s report; `None` when the connection ended without one.
    pub report: Option<WireReport>,
    /// Whether the hooks role asked for the component.
    pub needed_component: bool,
    /// The `Refused` reason, if the hooks role refused.
    pub refused: Option<String>,
    /// Bytes asked for by `ReadChunk`.
    pub read_asked: u64,
    pub fetches: Vec<FetchRequest>,
    pub metadata_asked: Vec<String>,
}

impl Seen {
    pub fn report(&self) -> &WireReport {
        self.report.as_ref().expect("the run ended with a report")
    }
}

/// A run request.
pub struct Run<'a> {
    pub wasm: &'a Bytes,
    pub name: &'a str,
    pub trigger: WireTrigger,
    pub limits: WireLimits,
    /// The bytes sent after `NeedComponent`; the component itself when `None`.
    pub upload: Option<Bytes>,
}

impl<'a> Run<'a> {
    pub fn pre_commit(wasm: &'a Bytes, name: &'a str) -> Self {
        Self {
            wasm,
            name,
            trigger: WireTrigger::PreCommit,
            limits: pre_commit_limits(),
            upload: None,
        }
    }
}

/// Opens an in-process connection to the hooks role and says hello.
async fn open(
    runtime: &Arc<Runtime>,
    settings: &Arc<ServerSettings>,
) -> rustdrive_hooks_protocol::CallerFramed<tokio::io::DuplexStream> {
    let (ours, theirs) = tokio::io::duplex(4 * MAX_FRAME);
    let (runtime, settings) = (runtime.clone(), settings.clone());
    tokio::spawn(async move {
        let _ = connection(theirs, &settings, &runtime).await;
    });
    let mut framed = caller(ours);
    let hello = CallerMessage::Hello {
        version: PROTOCOL_VERSION,
        token: TOKEN.into(),
    };
    framed.send(hello).await.unwrap();
    framed
}

/// Validates `wasm`: `Ok((world, version))` or `Err(mismatch)`.
pub async fn validate(runtime: &Arc<Runtime>, wasm: &Bytes) -> Result<(String, String), String> {
    let mut framed = open(runtime, &settings()).await;
    let size = wasm.len() as u64;
    framed.send(CallerMessage::Validate { size }).await.unwrap();
    for part in parts(wasm) {
        framed.send(part).await.unwrap();
    }
    match framed.next().await.unwrap().unwrap() {
        WorkerMessage::Validated { world, version } => Ok((world, version)),
        WorkerMessage::Invalid { mismatch } => Err(mismatch),
        other => panic!("unexpected answer {other:?}"),
    }
}

/// Runs `run` against the hooks role, answering its host calls from `script`.
pub async fn run(runtime: &Arc<Runtime>, run: Run<'_>, script: &Script) -> Seen {
    let mut framed = open(runtime, &settings()).await;
    let request = CallerMessage::Run {
        sha256: sha256_hex(run.wasm),
        trigger: run.trigger,
        file: file(run.name, script.content.len() as u64),
        limits: run.limits,
        traceparent: None,
    };
    framed.send(request).await.unwrap();
    let mut seen = Seen {
        report: None,
        needed_component: false,
        refused: None,
        read_asked: 0,
        fetches: Vec::new(),
        metadata_asked: Vec::new(),
    };
    let upload = run.upload.unwrap_or_else(|| run.wasm.clone());
    while let Some(Ok(message)) = framed.next().await {
        if script.vanish && is_host_call(&message) {
            return seen;
        }
        let answer = match message {
            WorkerMessage::Done { report } => {
                seen.report = Some(report);
                break;
            }
            WorkerMessage::Refused { reason } => {
                seen.refused = Some(reason);
                break;
            }
            WorkerMessage::NeedComponent => {
                seen.needed_component = true;
                send_component(&mut framed, &upload).await;
                continue;
            }
            other => answer(other, script, &mut seen),
        };
        if let Some(answer) = answer.filter(|_| !script.silent) {
            framed.send(answer).await.unwrap();
        }
    }
    seen
}

fn is_host_call(message: &WorkerMessage) -> bool {
    matches!(
        message,
        WorkerMessage::ReadChunk { .. }
            | WorkerMessage::GetMetadata { .. }
            | WorkerMessage::HttpFetch { .. }
    )
}

async fn send_component(
    framed: &mut rustdrive_hooks_protocol::CallerFramed<tokio::io::DuplexStream>,
    wasm: &Bytes,
) {
    let size = wasm.len() as u64;
    framed
        .send(CallerMessage::Component { size })
        .await
        .unwrap();
    for part in parts(wasm) {
        framed.send(part).await.unwrap();
    }
}

/// The scripted answer to a host call.
fn answer(message: WorkerMessage, script: &Script, seen: &mut Seen) -> Option<CallerMessage> {
    match message {
        WorkerMessage::ReadChunk { offset, len } => {
            seen.read_asked += u64::from(len);
            Some(CallerMessage::Chunk {
                data: slice(&script.content, offset, len),
            })
        }
        WorkerMessage::GetMetadata { namespace } => {
            seen.metadata_asked.push(namespace);
            Some(CallerMessage::Metadata {
                doc: script.metadata.clone(),
            })
        }
        WorkerMessage::HttpFetch { request } => {
            seen.fetches.push(request);
            Some(CallerMessage::Fetched {
                result: script.fetch.clone(),
            })
        }
        _ => None,
    }
}

fn slice(data: &Bytes, offset: u64, len: u32) -> Bytes {
    let start = usize::try_from(offset)
        .unwrap_or(usize::MAX)
        .min(data.len());
    let end = start.saturating_add(len as usize).min(data.len());
    data.slice(start..end)
}

pub fn file(name: &str, size: u64) -> WireFile {
    WireFile {
        node_id: "0190b5d6-0000-7000-8000-000000000001".into(),
        version_id: "0190b5d6-0000-7000-8000-000000000002".into(),
        name: name.into(),
        mime: "application/octet-stream".into(),
        size,
        path: format!("/inbox/{name}"),
    }
}
