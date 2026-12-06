//! The `hooks` role (decisions C14 and C15 of phase 5): runs tenant WebAssembly components
//! implementing `rustdrive:hooks/upload-hook` (`wit/rustdrive-hooks.wit`) in a wasmtime
//! sandbox and serves callers over `rustdrive-hooks-protocol`. It holds no database, blob
//! store, KMS or identity settings and never writes anything.
//!
//! Modules (W2-HOOK-RUNTIME fills those marked as skeletons):
//! - [`bindings`]: the generated bindings of the WIT world.
//! - [`engine`]: the shared wasmtime `Engine` (component model, cranelift, fuel, epochs).
//! - [`limits`]: the per-run `ResourceLimiter` and epoch deadline (skeleton).
//! - [`wasi`]: the WASI preview-2 subset linked into every run (skeleton).
//! - [`host`]: the `host` interface, forwarded to the caller over the connection (skeleton).
//! - [`validate`]: whether a component implements a supported world (skeleton).
//! - [`cache`]: compiled components by SHA-256 (skeleton).
//! - [`server`]: the listener and the `Hello` token check.

pub mod bindings;
pub mod cache;
pub mod engine;
pub mod host;
pub mod limits;
pub mod server;
pub mod validate;
pub mod wasi;

pub use server::{ServerSettings, serve};
