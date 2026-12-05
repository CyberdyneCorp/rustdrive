//! Buckets (task 2.2, decision C6 of D-4a.6): `ListBuckets` lists the drives and aliases the
//! caller can read (`object_paths::list_buckets`); `HeadBucket` and `GetBucketLocation` resolve one
//! (`object_paths::resolve_bucket`; a missing or unreadable bucket is `404 NoSuchBucket`).
//!
//! Owned by W2-S3-READ.

#![allow(
    clippy::unused_async,
    reason = "the bodies are stubs until their stream lands; the signatures are final (C17)"
)]

use s3s::dto::{
    GetBucketLocationInput, GetBucketLocationOutput, HeadBucketInput, HeadBucketOutput,
    ListBucketsInput, ListBucketsOutput,
};
use s3s::{S3Request, S3Response, S3Result};

use crate::service::S3Gateway;
use crate::unsupported::not_implemented;

pub async fn list_buckets(
    _gateway: &S3Gateway,
    _req: S3Request<ListBucketsInput>,
) -> S3Result<S3Response<ListBucketsOutput>> {
    Err(not_implemented("ListBuckets"))
}

pub async fn head_bucket(
    _gateway: &S3Gateway,
    _req: S3Request<HeadBucketInput>,
) -> S3Result<S3Response<HeadBucketOutput>> {
    Err(not_implemented("HeadBucket"))
}

pub async fn get_bucket_location(
    _gateway: &S3Gateway,
    _req: S3Request<GetBucketLocationInput>,
) -> S3Result<S3Response<GetBucketLocationOutput>> {
    Err(not_implemented("GetBucketLocation"))
}
