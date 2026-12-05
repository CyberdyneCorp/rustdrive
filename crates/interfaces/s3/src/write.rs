//! `PutObject`, `CopyObject`, `DeleteObject` and `DeleteObjects` (task 2.4) through the shared upload,
//! copy and trash use cases, so versions, events and audit rows are a REST upload's; missing
//! parent folders are created (decision C8 of D-4a.6).
//!
//! Owned by W2-S3-WRITE.

#![allow(
    clippy::unused_async,
    reason = "the bodies are stubs until their stream lands; the signatures are final (C17)"
)]

use s3s::dto::{
    CopyObjectInput, CopyObjectOutput, DeleteObjectInput, DeleteObjectOutput, DeleteObjectsInput,
    DeleteObjectsOutput, PutObjectInput, PutObjectOutput,
};
use s3s::{S3Request, S3Response, S3Result};

use crate::service::S3Gateway;
use crate::unsupported::not_implemented;

pub async fn put_object(
    _gateway: &S3Gateway,
    _req: S3Request<PutObjectInput>,
) -> S3Result<S3Response<PutObjectOutput>> {
    Err(not_implemented("PutObject"))
}

pub async fn copy_object(
    _gateway: &S3Gateway,
    _req: S3Request<CopyObjectInput>,
) -> S3Result<S3Response<CopyObjectOutput>> {
    Err(not_implemented("CopyObject"))
}

pub async fn delete_object(
    _gateway: &S3Gateway,
    _req: S3Request<DeleteObjectInput>,
) -> S3Result<S3Response<DeleteObjectOutput>> {
    Err(not_implemented("DeleteObject"))
}

pub async fn delete_objects(
    _gateway: &S3Gateway,
    _req: S3Request<DeleteObjectsInput>,
) -> S3Result<S3Response<DeleteObjectsOutput>> {
    Err(not_implemented("DeleteObjects"))
}
