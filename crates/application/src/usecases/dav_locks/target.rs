//! A WebDAV path to the node it names (decision C17 of D-4a.6).
//!
//! `/` lists the buckets (no node), `/<bucket>/<path>` is resolved through
//! `object_paths`; a folder-scoped credential sees its folder as `/` itself.

use rustdrive_domain::Protocol;

use crate::credentials::Principal;
use crate::error::AppError;
use crate::usecases::Services;
use crate::usecases::object_paths::{Resolved, resolve_bucket, resolve_path, scope_root};

/// Resolves `path` (relative to `/dav`, decoded) for `principal`: the node there, or the place
/// one would be created; `None` for `/` without a folder-scoped credential, the bucket list,
/// which no one can lock. An unknown or unreadable bucket is 404 `not_found`, like any
/// unreadable node.
pub async fn resolve(
    s: &Services,
    principal: &Principal,
    path: &str,
) -> Result<Option<Resolved>, AppError> {
    if let Some(root) = scope_root(s, principal).await? {
        return Ok(Some(resolve_path(s, &root, path).await?));
    }
    let trimmed = path.trim_start_matches('/');
    let (bucket, rest) = trimmed.split_once('/').unwrap_or((trimmed, ""));
    if bucket.is_empty() {
        return Ok(None);
    }
    let bucket = resolve_bucket(s, principal, bucket, Protocol::Dav).await?;
    Ok(Some(resolve_path(s, &bucket.root, rest).await?))
}
