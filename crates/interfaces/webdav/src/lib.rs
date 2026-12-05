//! The WebDAV endpoint (`--role dav`, design D-4a.3, decision C17 of D-4a.6).
//!
//! Every request under `/dav` passes [`tls`], then [`auth`] (HTTP Basic with an app password),
//! then a dav-server handler built for its [`Principal`](rustdrive_application::credentials::Principal):
//! the [`fs`] filesystem resolves `/dav/<bucket>/<path>` through `usecases::object_paths`, dead
//! properties go to `dav.props` ([`props`]), and locks live in the shared `dav_locks` table
//! ([`locks`]), never in dav-server's in-memory lock system. `Depth: infinity` is refused.
//!
//! Module ownership (streams.md section 1.1):
//! - [`handler`] (W1-CORE): the router, the per-request pipeline and the error mapping.
//! - [`auth`], [`tls`], [`fs`], [`props`] (W2-DAV).
//! - [`locks`] (W2-DAV-LOCKS).
//!
//! Until their streams land, the filesystem answers `501 Not Implemented` and LOCK is not
//! offered.

pub mod auth;
pub mod fs;
pub mod handler;
pub mod locks;
pub mod props;
pub mod tls;

pub use handler::{DavGateway, DavSettings, router};
