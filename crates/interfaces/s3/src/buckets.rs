//! Buckets (task 2.2, decision C6 of D-4a.6): `ListBuckets` lists the drives and aliases the
//! caller can read (`object_paths::list_buckets`); `HeadBucket` and `GetBucketLocation` resolve one
//! (`object_paths::resolve_bucket`; a missing or unreadable bucket is `404 NoSuchBucket`, and
//! says nothing about whether it exists).
//!
//! Owned by W2-S3-READ.

use rustdrive_application::credentials::Principal;
use rustdrive_application::usecases::object_paths::{self, Bucket};
use rustdrive_application::{AppError, ErrorCode, Services};
use rustdrive_domain::Protocol;
use s3s::dto::{
    Bucket as S3Bucket, BucketLocationConstraint, GetBucketLocationInput, GetBucketLocationOutput,
    HeadBucketInput, HeadBucketOutput, ListBucketsInput, ListBucketsOutput, Owner,
};
use s3s::{S3Error, S3ErrorCode, S3Request, S3Response, S3Result};

use crate::auth::principal;
use crate::service::{S3Gateway, s3_error};

/// The region `GetBucketLocation` answers with no constraint (S3's legacy default).
const DEFAULT_REGION: &str = "us-east-1";

pub async fn list_buckets(
    gateway: &S3Gateway,
    req: S3Request<ListBucketsInput>,
) -> S3Result<S3Response<ListBucketsOutput>> {
    let principal = principal(gateway, &req).await?;
    let gateway = &gateway.route(&principal).await?;
    let buckets = object_paths::list_buckets(gateway.services(), &principal, Protocol::S3)
        .await
        .map_err(|err| s3_error(&err))?;
    let owner = principal.ctx.subject.as_str().to_owned();
    Ok(S3Response::new(ListBucketsOutput {
        buckets: Some(buckets.iter().map(bucket).collect()),
        owner: Some(Owner {
            display_name: Some(owner.clone()),
            id: Some(owner),
        }),
        ..ListBucketsOutput::default()
    }))
}

pub async fn head_bucket(
    gateway: &S3Gateway,
    req: S3Request<HeadBucketInput>,
) -> S3Result<S3Response<HeadBucketOutput>> {
    let principal = principal(gateway, &req).await?;
    let gateway = &gateway.route(&principal).await?;
    resolve(gateway.services(), &principal, &req.input.bucket).await?;
    Ok(S3Response::new(HeadBucketOutput {
        bucket_region: Some(gateway.settings().region.clone()),
        ..HeadBucketOutput::default()
    }))
}

pub async fn get_bucket_location(
    gateway: &S3Gateway,
    req: S3Request<GetBucketLocationInput>,
) -> S3Result<S3Response<GetBucketLocationOutput>> {
    let principal = principal(gateway, &req).await?;
    let gateway = &gateway.route(&principal).await?;
    resolve(gateway.services(), &principal, &req.input.bucket).await?;
    let region = &gateway.settings().region;
    let location_constraint =
        (region != DEFAULT_REGION).then(|| BucketLocationConstraint::from(region.clone()));
    Ok(S3Response::new(GetBucketLocationOutput {
        location_constraint,
    }))
}

/// The S3 bucket `name` names for the principal; `NoSuchBucket` when it names none they can
/// read (unavailable dependencies stay `503`).
pub(crate) async fn resolve(
    services: &Services,
    principal: &Principal,
    name: &str,
) -> S3Result<Bucket> {
    object_paths::resolve_bucket(services, principal, name, Protocol::S3)
        .await
        .map_err(|err| bucket_error(&err))
}

fn bucket_error(err: &AppError) -> S3Error {
    if err.code() == ErrorCode::NotFound {
        S3Error::with_message(
            S3ErrorCode::NoSuchBucket,
            "The specified bucket does not exist",
        )
    } else {
        s3_error(err)
    }
}

fn bucket(bucket: &Bucket) -> S3Bucket {
    S3Bucket {
        name: Some(bucket.name.to_string()),
        creation_date: Some(bucket.root.created_at.into()),
        ..S3Bucket::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_not_found_becomes_no_such_bucket() {
        let missing = bucket_error(&AppError::not_found());
        assert_eq!(*missing.code(), S3ErrorCode::NoSuchBucket);
        let down = bucket_error(&AppError::new(ErrorCode::Unavailable, "graph down"));
        assert_eq!(*down.code(), S3ErrorCode::ServiceUnavailable);
    }
}
