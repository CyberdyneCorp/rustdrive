//! `ListObjectsV2` (task 2.2, decision C7 of D-4a.6): prefix, `delimiter=/`, `max-keys`,
//! `continuation-token` and `start-after` over `ObjectKeyIndex`, in key order, with each page
//! filtered through `AuthzPort::readable_nodes` and trashed nodes hidden.
//!
//! Owned by W2-S3-READ.

#![allow(
    clippy::unused_async,
    reason = "the bodies are stubs until their stream lands; the signatures are final (C17)"
)]

use s3s::dto::{ListObjectsV2Input, ListObjectsV2Output};
use s3s::{S3Request, S3Response, S3Result};

use crate::service::S3Gateway;
use crate::unsupported::not_implemented;

pub async fn list_objects_v2(
    _gateway: &S3Gateway,
    _req: S3Request<ListObjectsV2Input>,
) -> S3Result<S3Response<ListObjectsV2Output>> {
    Err(not_implemented("ListObjectsV2"))
}
