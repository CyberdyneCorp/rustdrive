//! The `rustdrive:hooks/host` interface: `read-chunk`, `get-metadata` and `http-fetch` are
//! forwarded to the caller over the connection; `set-metadata`, `add-label`,
//! `add-annotation` and `log` are collected into the run's report (decision C16).
//!
//! W2-HOOK-RUNTIME writes this module.
