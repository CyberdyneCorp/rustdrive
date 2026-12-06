//! The examples harness: runs a hook component built from `examples/hooks/*/` against an
//! in-memory `host`, with the hooks role's default limits (fuel, 64 MiB of memory, 16 MiB of
//! reads, 64 KiB of logs, the 2 s pre-commit and 30 s post-commit budgets on a 10 ms epoch
//! ticker) and its WASI subset, stdout and stderr going to the log, and reports what the run
//! would have written, with the fuel and memory it used. A run that ends on a limit or a trap is an `Err` of the harness.
//!
//! It links wasmtime directly, like `rustdrive-hooks-wasmtime` does; once that crate runs
//! components, the harness can move onto its runner. The host here never reaches a network:
//! `http-fetch` is always refused, as an unlisted host is by the egress guard.

pub mod samples;

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, bail};
use serde_json::Value;
use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Config, Engine, ResourceLimiter, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;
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
/// `hooks.pre_commit_budget_ms`.
pub const PRE_COMMIT_BUDGET: Duration = Duration::from_secs(2);
/// `hooks.post_commit_budget_ms`.
pub const POST_COMMIT_BUDGET: Duration = Duration::from_secs(30);
/// How often the epoch ticker advances the engine's epoch, as in the hooks role.
pub const EPOCH_TICK: Duration = Duration::from_millis(10);
/// What stdout and stderr may hold before a write traps; the log keeps [`MAX_LOG_BYTES`].
const OUTPUT_PIPE_BYTES: usize = 1024 * 1024;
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
    /// The largest linear memory the run grew to, in bytes.
    pub memory_peak: usize,
}

/// The store's limits, recording how far linear memory grew.
struct Limits {
    inner: StoreLimits,
    memory_peak: usize,
}

impl ResourceLimiter for Limits {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        let allowed = self.inner.memory_growing(current, desired, maximum)?;
        if allowed {
            self.memory_peak = self.memory_peak.max(desired);
        }
        Ok(allowed)
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        self.inner.table_growing(current, desired, maximum)
    }

    fn instances(&self) -> usize {
        self.inner.instances()
    }

    fn tables(&self) -> usize {
        self.inner.tables()
    }

    fn memories(&self) -> usize {
        self.inner.memories()
    }
}

/// The file a run sees: its description, its bytes and its other metadata documents.
pub struct Upload {
    pub file: FileInfo,
    pub content: Vec<u8>,
    pub metadata: HashMap<String, String>,
    /// The most one `read-chunk` answers, [`MAX_CHUNK_BYTES`] by default; a smaller cap
    /// checks that a hook reads on after a short chunk.
    pub chunk_cap: u32,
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
            chunk_cap: MAX_CHUNK_BYTES,
        }
    }

    /// The same upload, with `read-chunk` answering at most `cap` bytes per call.
    pub fn with_chunk_cap(mut self, cap: u32) -> Self {
        self.chunk_cap = cap;
        self
    }
}

struct RunState {
    wasi: WasiCtx,
    table: ResourceTable,
    limits: Limits,
    content: Vec<u8>,
    metadata: HashMap<String, String>,
    chunk_cap: u32,
    stdout: MemoryOutputPipe,
    stderr: MemoryOutputPipe,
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
        let len = u64::from(len.min(self.chunk_cap)).min(allowed) as usize;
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
        config
            .wasm_component_model(true)
            .consume_fuel(true)
            .epoch_interruption(true);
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

    /// The names of the interfaces `component` imports.
    pub fn imports(&self, component: &Component) -> Vec<String> {
        component
            .component_type()
            .imports(&self.engine)
            .map(|(name, _)| name.to_string())
            .collect()
    }

    /// Runs the component's `pre-commit` on `upload`.
    pub fn pre_commit(
        &self,
        component: &Component,
        upload: &Upload,
    ) -> anyhow::Result<(Verdict, Report)> {
        let mut store = self.store(upload, PRE_COMMIT_BUDGET)?;
        let verdict = self.with_ticker(|| {
            let hook = UploadHook::instantiate(&mut store, component, &self.linker)?;
            hook.call_pre_commit(&mut store, &upload.file)
        })?;
        Ok((verdict, finish(store)?))
    }

    /// Runs the component's `post-commit` on `upload`.
    pub fn post_commit(
        &self,
        component: &Component,
        upload: &Upload,
    ) -> anyhow::Result<(Result<(), String>, Report)> {
        let mut store = self.store(upload, POST_COMMIT_BUDGET)?;
        let outcome = self.with_ticker(|| {
            let hook = UploadHook::instantiate(&mut store, component, &self.linker)?;
            hook.call_post_commit(&mut store, &upload.file)
        })?;
        Ok((outcome, finish(store)?))
    }

    /// Runs `run` while a thread advances the engine's epoch every [`EPOCH_TICK`].
    fn with_ticker<T>(&self, run: impl FnOnce() -> T) -> T {
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    std::thread::sleep(EPOCH_TICK);
                    self.engine.increment_epoch();
                }
            });
            let result = run();
            done.store(true, Ordering::Relaxed);
            result
        })
    }

    /// A fresh store per run, its deadline `budget` away: no preopened directory, no
    /// environment, no arguments, empty stdin, stdout and stderr kept for the log.
    fn store(&self, upload: &Upload, budget: Duration) -> anyhow::Result<Store<RunState>> {
        let stdout = MemoryOutputPipe::new(OUTPUT_PIPE_BYTES);
        let stderr = MemoryOutputPipe::new(OUTPUT_PIPE_BYTES);
        let state = RunState {
            wasi: WasiCtx::builder()
                .stdout(stdout.clone())
                .stderr(stderr.clone())
                .build(),
            table: ResourceTable::new(),
            limits: Limits {
                inner: StoreLimitsBuilder::new()
                    .memory_size(MEMORY_BYTES)
                    .table_elements(10_000)
                    .instances(10)
                    .build(),
                memory_peak: 0,
            },
            content: upload.content.clone(),
            metadata: upload.metadata.clone(),
            chunk_cap: upload.chunk_cap,
            stdout,
            stderr,
            log_bytes: 0,
            report: Report::default(),
        };
        let mut store = Store::new(&self.engine, state);
        store.limiter(|state| &mut state.limits);
        store.set_fuel(FUEL_PER_RUN)?;
        let ticks = budget.as_millis() / EPOCH_TICK.as_millis();
        store.set_epoch_deadline(u64::try_from(ticks)?);
        store.epoch_deadline_trap();
        Ok(store)
    }
}

/// The run's report, with its stdout lines logged at level 2 and stderr lines at level 3.
fn finish(store: Store<RunState>) -> anyhow::Result<Report> {
    use rustdrive::hooks::host::Host;

    let fuel_used = FUEL_PER_RUN - store.get_fuel()?;
    let mut state = store.into_data();
    for (level, pipe) in [(2, state.stdout.clone()), (3, state.stderr.clone())] {
        let output = pipe.contents();
        for line in String::from_utf8_lossy(&output).lines() {
            state.log(level, line.to_string());
        }
    }
    let mut report = state.report;
    report.fuel_used = fuel_used;
    report.memory_peak = state.limits.memory_peak;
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
    fn a_run_past_its_budget_is_interrupted() {
        let harness = Harness::new().unwrap();
        let wat = r#"(component
            (core module $m (func (export "spin") (loop $l (br $l))))
            (core instance $i (instantiate $m))
            (func (export "spin") (canon lift (core func $i "spin"))))"#;
        let component = harness.load(wat.as_bytes()).unwrap();
        let upload = Upload::new("a", "text/plain", Vec::new());
        let mut store = harness.store(&upload, Duration::from_millis(50)).unwrap();
        let error = harness
            .with_ticker(|| {
                let instance = harness.linker.instantiate(&mut store, &component)?;
                let spin = instance.get_typed_func::<(), ()>(&mut store, "spin")?;
                spin.call(&mut store, ())
            })
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<wasmtime::Trap>(),
            Some(&wasmtime::Trap::Interrupt)
        );
    }

    #[test]
    fn stdout_and_stderr_go_to_the_log() {
        use wasmtime_wasi::p2::OutputStream;

        let harness = Harness::new().unwrap();
        let upload = Upload::new("a", "text/plain", Vec::new());
        let mut store = harness.store(&upload, PRE_COMMIT_BUDGET).unwrap();
        let state = store.data_mut();
        state.stdout.write("one\ntwo\n".into()).unwrap();
        state.stderr.write("oops\n".into()).unwrap();
        let logs = finish(store).unwrap().logs;
        assert_eq!(
            logs,
            [(2, "one".into()), (2, "two".into()), (3, "oops".into())]
        );
    }

    #[test]
    fn the_chunk_cap_shortens_each_read() {
        let harness = Harness::new().unwrap();
        let upload = Upload::new("a", "text/plain", b"hello".to_vec()).with_chunk_cap(2);
        let mut store = harness.store(&upload, PRE_COMMIT_BUDGET).unwrap();
        let state = store.data_mut();
        assert_eq!(state.read_chunk(0, 10).unwrap(), b"he");
        assert_eq!(state.read_chunk(4, 10).unwrap(), b"o");
    }

    #[test]
    fn the_host_reads_within_the_file_and_refuses_fetches() {
        let harness = Harness::new().unwrap();
        let upload = Upload::new("a", "text/plain", b"hello".to_vec());
        let mut store = harness.store(&upload, PRE_COMMIT_BUDGET).unwrap();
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
