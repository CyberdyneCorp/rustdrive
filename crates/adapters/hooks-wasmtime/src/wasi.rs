//! The WASI preview-2 subset every run links (decision C15): `wasi:cli`, `wasi:io`,
//! `wasi:clocks` and `wasi:random` through `wasmtime-wasi`, with no preopened directory, no
//! environment, no arguments, empty stdin, and stdout/stderr into the run's log (64 KiB). A
//! component importing `wasi:sockets` or `wasi:http` is `invalid_component`.
//!
//! W2-HOOK-RUNTIME writes this module.
