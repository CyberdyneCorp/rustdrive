//! The `EgressClient` adapter (decision C5 of phase 5): HTTPS only, no userinfo, the tenant
//! allowlist checked before DNS, every resolved address checked against the blocked ranges,
//! the connection pinned to the checked addresses (SNI on the host name), no redirects, no
//! proxy from the environment, a total timeout and a response-size cap.
//!
//! Modules:
//! - [`client`]: `EgressGuard`, the `EgressClient` implementation over reqwest.
//! - [`resolver`]: the injected DNS `Resolver` (a test double drives rebinding tests).
//! - [`ranges`]: the blocked IPv4 and IPv6 ranges, IPv4-mapped and IPv4-compatible
//!   addresses judged as their IPv4.
//! - `target`: the URL, scheme and allowlist checks that run before DNS.
//! - `stream`: `send_stream` (phase 6, decision C9): the same checks for a streamed request
//!   body, under per-call limits (Arweave uploads).
//!
//! The rules are documented in `docs/security/egress.md`. Every test of a refusal is named
//! `ssrf_*`, so `.github/workflows/ssrf.yml` runs them all.

pub mod client;
pub mod ranges;
pub mod resolver;
mod stream;
mod target;

#[cfg(test)]
mod tests;

pub use client::{EgressGuard, EgressSettings, SetupError};
pub use resolver::{Resolver, SystemResolver};
