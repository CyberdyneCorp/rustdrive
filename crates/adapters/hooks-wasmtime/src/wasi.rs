//! The WASI preview-2 subset every run links (decision C15): `wasi:cli`, `wasi:io`,
//! `wasi:clocks` and `wasi:random` through `wasmtime-wasi`, with no preopened directory, no
//! environment, no arguments, empty stdin, and stdout/stderr into the run's log (64 KiB).
//! `wasi:filesystem`, `wasi:sockets` and `wasi:http` are never linked, and validation refuses a
//! component importing them ([`FORBIDDEN_PACKAGES`]).

use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use tokio::io::AsyncWrite;
use wasmtime::component::{HasData, Linker, ResourceTable};
use wasmtime_wasi::cli::{IsTerminal, StdoutStream, WasiCli, WasiCliView};
use wasmtime_wasi::clocks::{WasiClocks, WasiClocksView};
use wasmtime_wasi::p2::bindings::{cli, clocks, io as wasi_io, random};
use wasmtime_wasi::random::WasiRandom;
use wasmtime_wasi::{WasiCtx, WasiView};

use crate::logs::{LogBuffer, Stdio};

/// Interface packages a hook may not import: no filesystem, no sockets, no HTTP of its own.
pub const FORBIDDEN_PACKAGES: [&str; 3] = ["wasi:filesystem/", "wasi:sockets/", "wasi:http/"];

/// The `HasData` of the `wasi:io` interfaces, implemented on the resource table.
struct Io;

impl HasData for Io {
    type Data<'a> = &'a mut ResourceTable;
}

/// Adds the subset to `linker`.
pub fn add_to_linker<T: WasiView + 'static>(linker: &mut Linker<T>) -> wasmtime::Result<()> {
    let l = linker;
    wasi_io::error::add_to_linker::<T, Io>(l, |t| t.ctx().table)?;
    wasi_io::poll::add_to_linker::<T, Io>(l, |t| t.ctx().table)?;
    wasi_io::streams::add_to_linker::<T, Io>(l, |t| t.ctx().table)?;
    clocks::wall_clock::add_to_linker::<T, WasiClocks>(l, T::clocks)?;
    clocks::monotonic_clock::add_to_linker::<T, WasiClocks>(l, T::clocks)?;
    random::random::add_to_linker::<T, WasiRandom>(l, |t| t.ctx().ctx.random())?;
    random::insecure::add_to_linker::<T, WasiRandom>(l, |t| t.ctx().ctx.random())?;
    random::insecure_seed::add_to_linker::<T, WasiRandom>(l, |t| t.ctx().ctx.random())?;
    cli::exit::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::environment::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::stdin::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::stdout::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::stderr::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::terminal_input::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::terminal_output::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::terminal_stdin::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::terminal_stdout::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::terminal_stderr::add_to_linker::<T, WasiCli>(l, T::cli)?;
    Ok(())
}

/// The WASI context of one run: nothing but stdout and stderr into `logs` (stdin is closed,
/// there are no arguments, environment variables or preopened directories).
pub fn context(logs: &Arc<Mutex<LogBuffer>>) -> WasiCtx {
    WasiCtx::builder()
        .stdout(LogStream::new(logs, Stdio::Stdout))
        .stderr(LogStream::new(logs, Stdio::Stderr))
        .build()
}

/// A WASI output stream into the run's log. Writes always succeed, also past the log cap, so
/// a chatty component is never failed by its own output.
#[derive(Debug, Clone)]
struct LogStream {
    logs: Arc<Mutex<LogBuffer>>,
    stream: Stdio,
}

impl LogStream {
    fn new(logs: &Arc<Mutex<LogBuffer>>, stream: Stdio) -> Self {
        Self {
            logs: logs.clone(),
            stream,
        }
    }
}

impl IsTerminal for LogStream {
    fn is_terminal(&self) -> bool {
        false
    }
}

impl StdoutStream for LogStream {
    fn async_stream(&self) -> Box<dyn AsyncWrite + Send + Sync> {
        Box::new(self.clone())
    }
}

impl AsyncWrite for LogStream {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if let Ok(mut logs) = self.logs.lock() {
            logs.write(self.stream, buf);
        }
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}
