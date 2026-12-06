//! The examples harness: runs a hook component built from `examples/hooks/*/` against an
//! in-memory `host`, with the hooks role's default limits (fuel, 64 MiB of memory, 16 MiB of
//! reads, 64 KiB of logs) and its WASI subset, and reports what the run would have written.
//!
//! It links wasmtime directly, like `rustdrive-hooks-wasmtime` does; once that crate runs
//! components, the harness can move onto its runner. The host here never reaches a network:
//! `http-fetch` is always refused, as an unlisted host is by the egress guard.

pub mod samples;

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, bail};
use serde_json::Value;
use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};

wasmtime::component::bindgen!({
    path: "../../wit/rustdrive-hooks.wit",
    world: "upload-hook",
});

// The world's `use types.{file-info, verdict}` makes `FileInfo` and `Verdict` public here.
use rustdrive::hooks::types::{Request, Response};

/// `hooks.fuel_per_run`.
pub const FUEL_PER_RUN: u64 = 5_000_000_000;
/// `hooks.memory_bytes`.
pub const MEMORY_BYTES: usize = 64 * 1024 * 1024;
/// `hooks.max_read_bytes`.
pub const MAX_READ_BYTES: u64 = 16 * 1024 * 1024;
/// The most one `read-chunk` answers (`rustdrive_hooks_protocol::MAX_CHUNK_BYTES`): a hook
/// asking for more gets a shorter chunk and reads on.
pub const MAX_CHUNK_BYTES: u32 = 768 * 1024;
/// Logs kept per run.
pub const MAX_LOG_BYTES: usize = 64 * 1024;
/// The largest metadata document (`metadata.max_doc_bytes`).
pub const MAX_DOC_BYTES: usize = 64 * 1024;
/// The interfaces a hook may import (decision C15): the host and the WASI subset.
pub const ALLOWED_IMPORTS: &[&str] = &[
    "rustdrive:hooks/",
    "wasi:cli/",
    "wasi:io/",
    "wasi:clocks/",
    "wasi:random/",
];

/// The environment variable naming the directory of built components.
pub const FIXTURES_ENV: &str = "RUSTDRIVE_HOOK_FIXTURES";

/// What a run asked the host to write, and what it cost.
#[derive(Debug, Default)]
pub struct Report {
    /// The document for `hook.<name>`, from the last successful `set-metadata`.
    pub metadata: Option<Value>,
    pub labels: Vec<String>,
    /// `(anchor, body)` pairs as JSON.
    pub annotations: Vec<(String, String)>,
    /// `(level, message)` pairs, within [`MAX_LOG_BYTES`].
    pub logs: Vec<(u8, String)>,
    pub bytes_read: u64,
    pub fuel_used: u64,
}

/// The file a run sees: its description, its bytes and its other metadata documents.
pub struct Upload {
    pub file: FileInfo,
    pub content: Vec<u8>,
    pub metadata: HashMap<String, String>,
}

impl Upload {
    /// An upload of `content` at `/name` with `mime`.
    pub fn new(name: &str, mime: &str, content: Vec<u8>) -> Self {
        let file = FileInfo {
            node_id: "00000000-0000-0000-0000-000000000001".into(),
            version_id: "00000000-0000-0000-0000-000000000002".into(),
            name: name.into(),
            mime: mime.into(),
            size: content.len() as u64,
            path: format!("/{name}"),
        };
        Self {
            file,
            content,
            metadata: HashMap::new(),
        }
    }
}

struct RunState {
    wasi: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
    content: Vec<u8>,
    metadata: HashMap<String, String>,
    log_bytes: usize,
    report: Report,
}

impl WasiView for RunState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl rustdrive::hooks::types::Host for RunState {}

impl rustdrive::hooks::host::Host for RunState {
    fn read_chunk(&mut self, offset: u64, len: u32) -> Result<Vec<u8>, String> {
        let allowed = MAX_READ_BYTES.saturating_sub(self.report.bytes_read);
        if allowed == 0 {
            return Err("the read limit of the run is reached".into());
        }
        let start = offset.min(self.content.len() as u64) as usize;
        let len = u64::from(len.min(MAX_CHUNK_BYTES)).min(allowed) as usize;
        let end = start.saturating_add(len).min(self.content.len());
        self.report.bytes_read += (end - start) as u64;
        Ok(self.content[start..end].to_vec())
    }

    fn get_metadata(&mut self, namespace: String) -> Option<String> {
        self.metadata.get(&namespace).cloned()
    }

    fn set_metadata(&mut self, doc_json: String) -> Result<(), String> {
        if doc_json.len() > MAX_DOC_BYTES {
            return Err(format!("the document is larger than {MAX_DOC_BYTES} bytes"));
        }
        match serde_json::from_str::<Value>(&doc_json) {
            Ok(doc @ Value::Object(_)) => {
                self.report.metadata = Some(doc);
                Ok(())
            }
            _ => Err("the document is not a JSON object".into()),
        }
    }

    fn add_label(&mut self, name: String) -> Result<(), String> {
        self.report.labels.push(name);
        Ok(())
    }

    fn add_annotation(&mut self, anchor_json: String, body_json: String) -> Result<(), String> {
        self.report.annotations.push((anchor_json, body_json));
        Ok(())
    }

    fn http_fetch(&mut self, _req: Request) -> Result<Response, String> {
        Err("blocked".into())
    }

    fn log(&mut self, level: u8, msg: String) {
        if self.log_bytes + msg.len() <= MAX_LOG_BYTES {
            self.log_bytes += msg.len();
            self.report.logs.push((level, msg));
        }
    }
}

/// An engine and linker shared by every run, as the hooks role keeps them.
pub struct Harness {
    engine: Engine,
    linker: Linker<RunState>,
}

impl Harness {
    pub fn new() -> anyhow::Result<Self> {
        let mut config = Config::new();
        config.wasm_component_model(true).consume_fuel(true);
        let engine = Engine::new(&config)?;
        let mut linker = Linker::new(&engine);
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker)?;
        UploadHook::add_to_linker::<_, HasSelf<_>>(&mut linker, |state| state)?;
        Ok(Self { engine, linker })
    }

    /// Compiles `wasm` and checks that it imports nothing beyond [`ALLOWED_IMPORTS`].
    pub fn load(&self, wasm: &[u8]) -> anyhow::Result<Component> {
        let component = Component::new(&self.engine, wasm)?;
        for (name, _) in component.component_type().imports(&self.engine) {
            if !ALLOWED_IMPORTS
                .iter()
                .any(|allowed| name.starts_with(allowed))
            {
                bail!("the component imports {name}, which hooks may not use");
            }
        }
        Ok(component)
    }

    /// Runs the component's `pre-commit` on `upload`.
    pub fn pre_commit(
        &self,
        component: &Component,
        upload: &Upload,
    ) -> anyhow::Result<(Verdict, Report)> {
        let mut store = self.store(upload)?;
        let hook = UploadHook::instantiate(&mut store, component, &self.linker)?;
        let verdict = hook.call_pre_commit(&mut store, &upload.file)?;
        Ok((verdict, finish(store)?))
    }

    /// Runs the component's `post-commit` on `upload`.
    pub fn post_commit(
        &self,
        component: &Component,
        upload: &Upload,
    ) -> anyhow::Result<(Result<(), String>, Report)> {
        let mut store = self.store(upload)?;
        let hook = UploadHook::instantiate(&mut store, component, &self.linker)?;
        let outcome = hook.call_post_commit(&mut store, &upload.file)?;
        Ok((outcome, finish(store)?))
    }

    /// A fresh store per run: no preopened directory, no environment, no arguments.
    fn store(&self, upload: &Upload) -> anyhow::Result<Store<RunState>> {
        let state = RunState {
            wasi: WasiCtx::builder().build(),
            table: ResourceTable::new(),
            limits: StoreLimitsBuilder::new()
                .memory_size(MEMORY_BYTES)
                .table_elements(10_000)
                .instances(10)
                .build(),
            content: upload.content.clone(),
            metadata: upload.metadata.clone(),
            log_bytes: 0,
            report: Report::default(),
        };
        let mut store = Store::new(&self.engine, state);
        store.limiter(|state| &mut state.limits);
        store.set_fuel(FUEL_PER_RUN)?;
        Ok(store)
    }
}

fn finish(store: Store<RunState>) -> anyhow::Result<Report> {
    let fuel_used = FUEL_PER_RUN - store.get_fuel()?;
    let mut report = store.into_data().report;
    report.fuel_used = fuel_used;
    Ok(report)
}

/// The bytes of the built component `name` (`<name>.wasm`, as `scripts/build_hooks.sh` names
/// it) from `$RUSTDRIVE_HOOK_FIXTURES` (a relative path is taken from the repository root),
/// else from `build/hooks` at the repository root.
/// `None` when the variable is unset and the component was not built, so a plain `cargo test`
/// skips; with the variable set, a missing component is an error.
pub fn built_component(name: &str) -> anyhow::Result<Option<Vec<u8>>> {
    let (dir, required) = match std::env::var_os(FIXTURES_ENV) {
        Some(dir) => (repository_root().join(dir), true),
        None => (repository_root().join("build/hooks"), false),
    };
    let path = dir.join(format!("{name}.wasm"));
    if !required && !path.exists() {
        return Ok(None);
    }
    let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
    Ok(Some(bytes))
}

/// The repository root (this crate lives in `examples/hooks`).
pub fn repository_root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive::hooks::host::Host;
    use rustdrive::hooks::types::Method;

    #[test]
    fn a_component_importing_the_filesystem_or_sockets_is_refused() {
        let harness = Harness::new().unwrap();
        let wat = r#"(component (import "wasi:filesystem/types@0.2.6" (instance)))"#;
        let error = harness.load(wat.as_bytes()).unwrap_err().to_string();
        assert!(error.contains("wasi:filesystem/types"), "{error}");
        let wat = r#"(component (import "wasi:sockets/tcp@0.2.6" (instance)))"#;
        assert!(harness.load(wat.as_bytes()).is_err());
    }

    #[test]
    fn a_component_importing_only_the_allowed_interfaces_loads() {
        let harness = Harness::new().unwrap();
        let wat = r#"(component
            (import "wasi:random/random@0.2.6" (instance))
            (import "rustdrive:hooks/host@0.1.0" (instance)))"#;
        harness.load(wat.as_bytes()).unwrap();
    }

    #[test]
    fn the_host_reads_within_the_file_and_refuses_fetches() {
        let harness = Harness::new().unwrap();
        let upload = Upload::new("a", "text/plain", b"hello".to_vec());
        let mut store = harness.store(&upload).unwrap();
        let state = store.data_mut();
        assert_eq!(state.read_chunk(3, 10).unwrap(), b"lo");
        assert_eq!(state.read_chunk(99, 10).unwrap(), b"");
        assert_eq!(state.report.bytes_read, 2);
        assert!(state.set_metadata("[1]".into()).is_err());
        let request = Request {
            method: Method::Get,
            url: "http://169.254.169.254/latest/meta-data".into(),
            headers: Vec::new(),
            body: None,
        };
        assert!(state.http_fetch(request).is_err());
    }
}
