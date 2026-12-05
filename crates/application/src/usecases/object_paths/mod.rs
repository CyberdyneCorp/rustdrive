//! From protocol names to nodes, for S3 and WebDAV (decision C17 of D-4a.6).
//!
//! Both protocols name things by path, not by ID: S3 by bucket and key, WebDAV by
//! `/dav/<slug>/<path>`. This module turns those names into nodes and checks a credential may
//! reach them, so the S3 and WebDAV crates never resolve paths or check scopes themselves.
//!
//! - [`buckets`]: a bucket name (drive slug, `personal`, or an S3-only alias) to its root
//!   folder; the buckets a principal sees; a folder-scoped WebDAV credential's root.
//! - [`paths`]: a `/`-separated path below a root to the node, or to the deepest existing
//!   folder and the names still missing (`find_child` per segment).
//! - [`list`]: S3 `ListObjectsV2` pages below a bucket, readable keys only (W2-S3-READ).
//! - [`authorize`]: the credential scope (read-only, folder root) first, then the user's own
//!   access through `access::authorize_node_for`. Every denial writes `authz.denied`.
//!
//! Nothing here caches across requests: dav-server's file system is path-based and calls back
//! for each step, and each call resolves afresh (W2-DAV).
//!
//! Errors follow the phase-2 rule: a bucket or node the caller cannot read (or that the
//! credential cannot reach) is 404 `not_found`; one they read but may not change is 403
//! `forbidden`; an undetermined graph answer is 503 `unavailable`, never a decision.

pub mod authorize;
pub mod buckets;
pub mod list;
pub mod paths;

#[cfg(test)]
mod tests;

pub use authorize::{authorize, reaches};
pub use buckets::{Bucket, BucketKind, list_buckets, resolve_bucket, scope_root};
pub use list::{ListObjects, ListedObject, ObjectListing, list_objects};
pub use paths::{Resolved, resolve_path, split_path};
