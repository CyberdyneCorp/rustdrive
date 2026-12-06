//! The `hooks` role (decisions C14 and C15 of phase 5): runs tenant WebAssembly components
//! implementing `rustdrive:hooks/upload-hook` (`wit/rustdrive-hooks.wit`) in a wasmtime
//! sandbox and serves callers over `rustdrive-hooks-protocol`. It holds no database, blob
//! store, KMS or identity settings and never writes anything: a run's writes come back in its
//! report, and its reads and fetches are host calls the caller answers.
//!
//! Modules:
//! - [`bindings`]: the generated bindings of the WIT world.
//! - [`engine`]: the shared wasmtime `Engine` (component model, cranelift, fuel, epochs) and
//!   its epoch ticker.
//! - [`limits`]: the per-run `ResourceLimiter`, the limit clamp and the epoch deadline.
//! - [`wasi`]: the WASI preview-2 subset linked into every run.
//! - [`logs`]: a run's log, capped at 64 KiB.
//! - [`host`]: the `host` interface; reads, metadata and fetches go to the caller.
//! - [`link`]: the connection as a run's store holds it.
//! - [`validate`]: whether a component implements a supported world.
//! - [`cache`]: compiled components by SHA-256.
//! - [`run`]: one run, from a fresh store to its report.
//! - [`runtime`]: the engine, linker and cache of the process.
//! - [`server`]: the listener, the `Hello` token check and the protocol.

pub mod bindings;
pub mod cache;
pub mod engine;
pub mod host;
pub mod limits;
pub mod link;
pub mod logs;
pub mod run;
pub mod runtime;
pub mod server;
pub mod validate;
pub mod wasi;

pub use runtime::Runtime;
pub use server::{ServerSettings, serve, serve_with};
