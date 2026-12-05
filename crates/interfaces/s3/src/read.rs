//! `GetObject` and `HeadObject` (task 2.3): the current version's plaintext, `Range` and the
//! conditional headers, `x-amz-meta-*` from `s3.meta`; a denied read is `403` and audited.
//!
//! Owned by W2-S3-READ.

#![allow(
    clippy::unused_async,
    reason = "the bodies are stubs until their stream lands; the signatures are final (C17)"
)]

use s3s::dto::{GetObjectInput, GetObjectOutput, HeadObjectInput, HeadObjectOutput};
use s3s::{S3Request, S3Response, S3Result};

use crate::service::S3Gateway;
use crate::unsupported::not_implemented;

pub async fn get_object(
    _gateway: &S3Gateway,
    _req: S3Request<GetObjectInput>,
) -> S3Result<S3Response<GetObjectOutput>> {
    Err(not_implemented("GetObject"))
}

pub async fn head_object(
    _gateway: &S3Gateway,
    _req: S3Request<HeadObjectInput>,
) -> S3Result<S3Response<HeadObjectOutput>> {
    Err(not_implemented("HeadObject"))
}
