//! The `HookRunner` adapter of the api, worker, s3, dav and mcp roles (decision C16 of
//! phase 5): one connection to `hooks.endpoint` per validation or run, speaking
//! `rustdrive-hooks-protocol`. It never links wasmtime: API nodes never parse untrusted
//! WebAssembly.
//!
//! Modules (W2-HOOK-PIPELINE writes them):
//! - [`client`]: `HooksClient`, the `HookRunner` implementation; a connection that drops
//!   before `Done` is outcome `crashed`, an unreachable hooks role is 503.
//! - [`fetch`]: `http-fetch` served through the caller's `EgressClient` with the run's
//!   allowlist.
//! - [`metrics`]: run counts and durations by outcome.

pub mod client;
pub mod fetch;
pub mod metrics;
