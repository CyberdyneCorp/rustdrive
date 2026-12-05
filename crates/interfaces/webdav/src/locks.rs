//! WebDAV locks over the shared `dav_locks` table (task 3.4, decision C14 of D-4a.6), so a lock
//! taken on one node is seen by every node and by the REST write use cases (`423`).
//! dav-server's in-memory lock system is never used: a lock held only in one process would let
//! another node's write through.
//!
//! Owned by W2-DAV-LOCKS: a `DavLockSystem` for the request's principal (LOCK, refresh, UNLOCK
//! of the owner's tokens only, foreign UNLOCK `403`, timeouts capped at
//! `dav.max_lock_seconds`). Until then there is none, so dav-server answers LOCK and UNLOCK with
//! `405 Method Not Allowed` and writes are still refused under another user's lock by the use
//! cases.

use dav_server::ls::DavLockSystem;
use rustdrive_application::credentials::Principal;

use crate::handler::DavGateway;

/// The lock system for one request of `principal`; `None` until W2-DAV-LOCKS.
pub fn lock_system(
    _gateway: &DavGateway,
    _principal: &Principal,
) -> Option<Box<dyn DavLockSystem>> {
    None
}
