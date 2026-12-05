//! WebDAV locks across nodes (task 3.4, design D-4a.3, decision C14 of D-4a.6).
//!
//! Locks live in the shared `dav_locks` table, so a lock taken through one node holds on every
//! node, and every write use case honors them through [`super::locks::ensure_writable`]. This
//! module holds what the WebDAV lock system needs on top of that:
//!
//! - [`target`]: a WebDAV path (`/<bucket>/<path>`, or below a folder-scoped credential's
//!   root) to the node it names.
//! - [`manage`]: LOCK (with RFC 4918 conflict rules and a lock-null resource for an unmapped
//!   URL), refresh, UNLOCK (only the owner's own lock; anyone else `403`), discovery, and the
//!   release of a node's locks after a WebDAV DELETE or MOVE.
//! - [`check`]: whether a WebDAV write presents the tokens of the locks bearing on it, and
//!   whether an `If` header state token names a live lock.
//! - [`sweep`]: the `dav.lock_sweep` worker singleton.
//!
//! A lock is a write: taking one needs write access to the node (a reader could otherwise
//! block every writer). Timeouts are capped at `dav.max_lock_seconds`.

pub mod check;
pub mod manage;
pub mod sweep;
pub mod target;

#[cfg(test)]
mod tests;

pub use check::{conflicting, token_names_lock};
pub use manage::{Discovered, LockRequest, discover, lock, refresh, release, unlock};
pub use sweep::LockSweep;
pub use target::{DavTarget, resolve};
