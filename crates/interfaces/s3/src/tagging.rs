//! Object tagging (task 2.6, decision C11 of D-4a.6): tags are the `s3.tags` metadata
//! namespace, written with `MetadataWriter::Protocol(Protocol::S3)`.
//!
//! Owned by W2-S3-WRITE.

#![allow(
    clippy::unused_async,
    reason = "the bodies are stubs until their stream lands; the signatures are final (C17)"
)]

use s3s::dto::{
    DeleteObjectTaggingInput, DeleteObjectTaggingOutput, GetObjectTaggingInput,
    GetObjectTaggingOutput, PutObjectTaggingInput, PutObjectTaggingOutput,
};
use s3s::{S3Request, S3Response, S3Result};

use crate::service::S3Gateway;
use crate::unsupported::not_implemented;

pub async fn get_object_tagging(
    _gateway: &S3Gateway,
    _req: S3Request<GetObjectTaggingInput>,
) -> S3Result<S3Response<GetObjectTaggingOutput>> {
    Err(not_implemented("GetObjectTagging"))
}

pub async fn put_object_tagging(
    _gateway: &S3Gateway,
    _req: S3Request<PutObjectTaggingInput>,
) -> S3Result<S3Response<PutObjectTaggingOutput>> {
    Err(not_implemented("PutObjectTagging"))
}

pub async fn delete_object_tagging(
    _gateway: &S3Gateway,
    _req: S3Request<DeleteObjectTaggingInput>,
) -> S3Result<S3Response<DeleteObjectTaggingOutput>> {
    Err(not_implemented("DeleteObjectTagging"))
}
