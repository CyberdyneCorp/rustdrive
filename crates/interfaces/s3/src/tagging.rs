//! Object tagging (task 2.6, decision C11 of D-4a.6): tags are the `s3.tags` metadata
//! namespace, written with `MetadataWriter::Protocol(Protocol::S3)`, so the REST API reads
//! them (`GET /v1/files/{id}/metadata/s3.tags`) but cannot write them.
//!
//! Owned by W2-S3-WRITE.

use std::collections::BTreeMap;

use rustdrive_application::credentials::Principal;
use rustdrive_application::usecases::object_paths::{self, Resolved};
use rustdrive_application::usecases::s3_multipart::{object_metadata, put_tags};
use rustdrive_domain::{Access, Node, NodeKind};
use s3s::dto::{
    DeleteObjectTaggingInput, DeleteObjectTaggingOutput, GetObjectTaggingInput,
    GetObjectTaggingOutput, PutObjectTaggingInput, PutObjectTaggingOutput, Tag,
};
use s3s::{S3Request, S3Response, S3Result, s3_error};

use crate::auth;
use crate::service::{Routed, S3Gateway, s3_error};
use crate::write::{bucket, check_tags};

/// `GetObjectTagging`: the object's `s3.tags`, by key.
pub async fn get_object_tagging(
    gateway: &S3Gateway,
    req: S3Request<GetObjectTaggingInput>,
) -> S3Result<S3Response<GetObjectTaggingOutput>> {
    let principal = auth::principal(gateway, &req).await?;
    let gateway = &gateway.route(&principal).await?;
    let input = req.input;
    let operation = "s3.get_object_tagging";
    let node = object(
        gateway,
        &principal,
        (&input.bucket, &input.key),
        Access::Read,
        operation,
    )
    .await?;
    let metadata = object_metadata(gateway.services(), &principal, node.id)
        .await
        .map_err(|e| s3_error(&e))?;
    let tag_set = metadata
        .tags
        .into_iter()
        .map(|(key, value)| Tag {
            key: Some(key),
            value: Some(value),
        })
        .collect();
    Ok(S3Response::new(GetObjectTaggingOutput {
        tag_set,
        version_id: None,
    }))
}

/// `PutObjectTagging`: replaces the object's tags.
pub async fn put_object_tagging(
    gateway: &S3Gateway,
    req: S3Request<PutObjectTaggingInput>,
) -> S3Result<S3Response<PutObjectTaggingOutput>> {
    let principal = auth::principal(gateway, &req).await?;
    let gateway = &gateway.route(&principal).await?;
    let input = req.input;
    let mut tags = BTreeMap::new();
    for Tag { key, value } in input.tagging.tag_set {
        let key = key.ok_or_else(|| s3_error!(InvalidTag, "a tag has no key"))?;
        if tags.insert(key, value.unwrap_or_default()).is_some() {
            return Err(s3_error!(InvalidTag, "a tag key appears twice"));
        }
    }
    check_tags(&tags)?;
    let operation = "s3.put_object_tagging";
    let node = object(
        gateway,
        &principal,
        (&input.bucket, &input.key),
        Access::Write,
        operation,
    )
    .await?;
    put_tags(gateway.services(), &principal, node.id, tags)
        .await
        .map_err(|e| s3_error(&e))?;
    Ok(S3Response::new(PutObjectTaggingOutput::default()))
}

/// `DeleteObjectTagging`: removes the object's tags.
pub async fn delete_object_tagging(
    gateway: &S3Gateway,
    req: S3Request<DeleteObjectTaggingInput>,
) -> S3Result<S3Response<DeleteObjectTaggingOutput>> {
    let principal = auth::principal(gateway, &req).await?;
    let gateway = &gateway.route(&principal).await?;
    let input = req.input;
    let operation = "s3.delete_object_tagging";
    let node = object(
        gateway,
        &principal,
        (&input.bucket, &input.key),
        Access::Write,
        operation,
    )
    .await?;
    put_tags(gateway.services(), &principal, node.id, BTreeMap::new())
        .await
        .map_err(|e| s3_error(&e))?;
    Ok(S3Response::new(DeleteObjectTaggingOutput::default()))
}

/// The file at `key` in `bucket`, once the principal may do what needs `needed` on it
/// (`NoSuchKey` when it is missing or unreadable, `AccessDenied` when read-only).
async fn object(
    gateway: &Routed<'_>,
    principal: &Principal,
    (bucket_name, key): (&str, &str),
    needed: Access,
    operation: &'static str,
) -> S3Result<Node> {
    let bucket = bucket(gateway, principal, bucket_name).await?;
    let s = gateway.services();
    let node = match object_paths::resolve_path(s, &bucket.root, key).await {
        Ok(Resolved::Found(node)) if node.kind == NodeKind::File => node,
        Ok(_) => return Err(s3_error!(NoSuchKey)),
        Err(err) => return Err(s3_error(&err)),
    };
    object_paths::authorize(s, principal, &node, needed, operation)
        .await
        .map_err(|e| s3_error(&e))?;
    Ok(node)
}
