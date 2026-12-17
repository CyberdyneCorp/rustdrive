//! `PutObject`, `CopyObject`, `DeleteObject` and `DeleteObjects` (task 2.4) through the shared
//! upload and trash use cases, so versions, events and audit rows are a REST upload's; missing
//! parent folders are created (decision C8 of D-4a.6). A key ending in `/` sent with an empty
//! body is a folder marker and creates the folder.
//!
//! Also the helpers the other write modules share: bucket resolution, request bodies, `ETag`s
//! and `x-amz-meta-*` / tagging parsing.
//!
//! Owned by W2-S3-WRITE.

use std::collections::BTreeMap;

use futures::TryStreamExt;
use rustdrive_application::content::PlainStream;
use rustdrive_application::credentials::Principal;
use rustdrive_application::metrics::{Interface, count_upload};
use rustdrive_application::ports::blob_store::{BlobError, ByteStream};
use rustdrive_application::usecases::object_paths::{self, Bucket};
use rustdrive_application::usecases::s3_multipart::{
    self as writes, Deleted, ObjectMetadata, apply_metadata_after_commit, delete_key,
    ensure_folder, object_metadata, write_target,
};
use rustdrive_application::usecases::upload::{
    ReuseContent, StreamUpload, Uploaded, reuse_content, stream_upload,
};
use rustdrive_application::{AppError, ErrorCode};
use rustdrive_domain::{Access, Node, NodeKind, Protocol, UploadTarget, Version};
use s3s::dto::{
    CopyObjectInput, CopyObjectOutput, CopyObjectResult, CopySource, DeleteObjectInput,
    DeleteObjectOutput, DeleteObjectsInput, DeleteObjectsOutput, DeletedObject, ETag, Error,
    MetadataDirective, ObjectIdentifier, PutObjectInput, PutObjectOutput, StreamingBlob,
    TaggingDirective, Timestamp,
};
use s3s::stream::ByteStream as _;
use s3s::{S3Error, S3ErrorCode, S3Request, S3Response, S3Result, s3_error};

use crate::auth;
use crate::service::{Routed, S3Gateway, s3_error};
use crate::unsupported::{
    names_object_lock, refuse_acl, refuse_bypass, refuse_object_lock, refuse_version, requested_acl,
};

/// The MIME type of an object sent without `Content-Type`.
pub(crate) const DEFAULT_MIME_TYPE: &str = "application/octet-stream";
/// Tags per object, as S3 allows.
const MAX_TAGS: usize = 10;
/// Keys per `DeleteObjects` request, as S3 allows; more is `MalformedXML`.
const MAX_DELETE_KEYS: usize = 1000;

/// `PutObject`: a new file at the key (with its missing folders) or a new version of the file
/// there; `x-amz-meta-*` and the tagging header replace the object's `s3.meta` and `s3.tags`.
pub async fn put_object(
    gateway: &S3Gateway,
    req: S3Request<PutObjectInput>,
) -> S3Result<S3Response<PutObjectOutput>> {
    let principal = auth::principal(gateway, &req).await?;
    let gateway = &gateway.route(&principal).await?;
    refuse_object_lock(&req, names_object_lock!(req.input))?;
    let input = req.input;
    refuse_acl(requested_acl!(input))?;
    let bucket = bucket(gateway, &principal, &input.bucket).await?;
    let len = content_length(input.content_length, input.body.as_ref())?;
    if input.key.ends_with('/') {
        return put_folder(gateway, &principal, &bucket, &input.key, len).await;
    }
    let metadata = ObjectMetadata {
        meta: user_metadata(input.metadata),
        tags: parse_tagging(input.tagging.as_deref())?,
    };
    let s = gateway.services();
    let operation = "s3.put_object";
    let target = write_target(s, &principal, &bucket.root, &input.key, operation)
        .await
        .map_err(|e| s3_error(&e))?;
    let cmd = StreamUpload {
        target,
        mime_type: input
            .content_type
            .unwrap_or_else(|| DEFAULT_MIME_TYPE.into()),
        len,
        body: request_body(input.body),
    };
    let uploaded = stream_upload(s, &principal.ctx, cmd)
        .await
        .map_err(|e| s3_error(&e))?;
    finish_write(gateway, &principal, &uploaded, &metadata).await;
    Ok(S3Response::new(PutObjectOutput {
        e_tag: Some(object_etag(&uploaded.version)),
        size: i64::try_from(uploaded.version.size).ok(),
        ..PutObjectOutput::default()
    }))
}

/// A folder marker: creates the folder (and its parents); its body must be empty.
async fn put_folder(
    gateway: &Routed<'_>,
    principal: &Principal,
    bucket: &Bucket,
    key: &str,
    len: u64,
) -> S3Result<S3Response<PutObjectOutput>> {
    if len != 0 {
        return Err(s3_error!(
            InvalidArgument,
            "a key ending in / names a folder and takes no content"
        ));
    }
    let s = gateway.services();
    let folder = ensure_folder(s, principal, &bucket.root, key, "s3.put_object")
        .await
        .map_err(|e| s3_error(&e))?;
    Ok(S3Response::new(PutObjectOutput {
        e_tag: Some(ETag::Strong(writes::folder_etag(&folder))),
        ..PutObjectOutput::default()
    }))
}

/// Applies the object's metadata after a write: replaced for a new version, set for a new
/// file. The content is stored by then, so a failure is logged, not answered.
async fn finish_write(
    gateway: &Routed<'_>,
    principal: &Principal,
    uploaded: &Uploaded,
    metadata: &ObjectMetadata,
) {
    let failed =
        apply_metadata_after_commit(gateway.services(), principal, uploaded, metadata).await;
    if let Some(err) = &failed {
        log_metadata_failure(uploaded, err);
    }
}

/// An object stored without the metadata its request carried.
pub(crate) fn log_metadata_failure(uploaded: &Uploaded, err: &AppError) {
    tracing::error!(
        node = %uploaded.node.id,
        version = %uploaded.version.id,
        error = %err,
        "s3 object stored without its metadata"
    );
}

/// `CopyObject`: the source's current content as a new file or version at the key, sharing
/// its blob (nothing is uploaded again), within or across buckets. Metadata and tags are the
/// source's unless the directives say `REPLACE`; `REPLACE` takes the request's `Content-Type`
/// too. A copy onto itself must replace the metadata (400 `InvalidRequest` otherwise, as in
/// S3). A source version and the `x-amz-copy-source-if-*` conditions are `501`.
pub async fn copy_object(
    gateway: &S3Gateway,
    req: S3Request<CopyObjectInput>,
) -> S3Result<S3Response<CopyObjectOutput>> {
    let principal = auth::principal(gateway, &req).await?;
    let gateway = &gateway.route(&principal).await?;
    refuse_object_lock(&req, names_object_lock!(req.input))?;
    let input = req.input;
    refuse_unsupported_copy(&input)?;
    let source = copy_source(gateway, &principal, &input.copy_source, "s3.copy_object").await?;
    let bucket = bucket(gateway, &principal, &input.bucket).await?;
    let metadata = copied_metadata(gateway, &principal, &source, &input).await?;
    let s = gateway.services();
    let target = write_target(s, &principal, &bucket.root, &input.key, "s3.copy_object")
        .await
        .map_err(|e| s3_error(&e))?;
    let replace = is_replace(
        input
            .metadata_directive
            .as_ref()
            .map(MetadataDirective::as_str),
    );
    if !replace && target == (UploadTarget::NewVersion { file: source.id }) {
        return Err(s3_error!(
            InvalidRequest,
            "copying an object onto itself needs the REPLACE metadata directive"
        ));
    }
    let cmd = ReuseContent {
        source: source.id,
        target,
        mime_type: input.content_type.clone().filter(|_| replace),
    };
    let uploaded = reuse_content(s, &principal.ctx, cmd)
        .await
        .map_err(|e| s3_error(&e))?;
    finish_write(gateway, &principal, &uploaded, &metadata).await;
    Ok(S3Response::new(CopyObjectOutput {
        copy_object_result: Some(CopyObjectResult {
            e_tag: Some(object_etag(&uploaded.version)),
            last_modified: Some(Timestamp::from(uploaded.version.created_at)),
            ..CopyObjectResult::default()
        }),
        ..CopyObjectOutput::default()
    }))
}

/// The metadata a copy gets: the request's for a `REPLACE` directive, else the source's.
async fn copied_metadata(
    gateway: &Routed<'_>,
    principal: &Principal,
    source: &Node,
    input: &CopyObjectInput,
) -> S3Result<ObjectMetadata> {
    let replace_meta = is_replace(
        input
            .metadata_directive
            .as_ref()
            .map(MetadataDirective::as_str),
    );
    let replace_tags = is_replace(
        input
            .tagging_directive
            .as_ref()
            .map(TaggingDirective::as_str),
    );
    let stored = if replace_meta && replace_tags {
        ObjectMetadata::default()
    } else {
        object_metadata(gateway.services(), principal, source.id)
            .await
            .map_err(|e| s3_error(&e))?
    };
    Ok(ObjectMetadata {
        meta: if replace_meta {
            user_metadata(input.metadata.clone())
        } else {
            stored.meta
        },
        tags: if replace_tags {
            parse_tagging(input.tagging.as_deref())?
        } else {
            stored.tags
        },
    })
}

fn is_replace(directive: Option<&str>) -> bool {
    directive == Some(MetadataDirective::REPLACE)
}

/// What `CopyObject` does not do is refused, never ignored: a source version (versions are
/// read through the REST API), the copy-source conditions and ACLs.
fn refuse_unsupported_copy(input: &CopyObjectInput) -> S3Result<()> {
    refuse_acl(requested_acl!(input))?;
    if let CopySource::Bucket {
        version_id: Some(_),
        ..
    } = &input.copy_source
    {
        return Err(s3_error!(NotImplemented, "copying a source version"));
    }
    let conditional = input.copy_source_if_match.is_some()
        || input.copy_source_if_none_match.is_some()
        || input.copy_source_if_modified_since.is_some()
        || input.copy_source_if_unmodified_since.is_some();
    if conditional {
        return Err(s3_error!(
            NotImplemented,
            "x-amz-copy-source-if-* conditions"
        ));
    }
    Ok(())
}

/// The file `x-amz-copy-source` names, once the caller may read it (404 `NoSuchKey`
/// otherwise, recorded as `operation`).
pub(crate) async fn copy_source(
    gateway: &Routed<'_>,
    principal: &Principal,
    source: &CopySource,
    operation: &'static str,
) -> S3Result<Node> {
    let CopySource::Bucket {
        bucket: name, key, ..
    } = source
    else {
        return Err(s3_error!(NotImplemented, "copying from an access point"));
    };
    let bucket = bucket(gateway, principal, name).await?;
    let s = gateway.services();
    let node = object_paths::resolve_path(s, &bucket.root, key)
        .await
        .and_then(object_paths::Resolved::into_node)
        .map_err(|e| s3_error(&e))?;
    if node.kind != NodeKind::File {
        return Err(s3_error!(NoSuchKey));
    }
    object_paths::authorize(s, principal, &node, Access::Read, operation)
        .await
        .map_err(|e| s3_error(&e))?;
    Ok(node)
}

/// `DeleteObject`: the file to the trash (restorable through the REST API). A missing key is
/// no error, as in S3. A version ID other than `null` and the governance bypass are `501`.
pub async fn delete_object(
    gateway: &S3Gateway,
    req: S3Request<DeleteObjectInput>,
) -> S3Result<S3Response<DeleteObjectOutput>> {
    let principal = auth::principal(gateway, &req).await?;
    let gateway = &gateway.route(&principal).await?;
    refuse_bypass(&req)?;
    let input = req.input;
    refuse_version(input.version_id.as_deref())?;
    let bucket = bucket(gateway, &principal, &input.bucket).await?;
    let s = gateway.services();
    delete_key(s, &principal, &bucket.root, &input.key, "s3.delete_object")
        .await
        .map_err(|e| s3_error(&e))?;
    Ok(S3Response::new(DeleteObjectOutput::default()))
}

/// `DeleteObjects`: each key as `DeleteObject`, each failure reported on its own, a version ID
/// other than `null` too. The governance bypass, a header of the whole request, is `501`.
pub async fn delete_objects(
    gateway: &S3Gateway,
    req: S3Request<DeleteObjectsInput>,
) -> S3Result<S3Response<DeleteObjectsOutput>> {
    let principal = auth::principal(gateway, &req).await?;
    let gateway = &gateway.route(&principal).await?;
    refuse_bypass(&req)?;
    let input = req.input;
    if input.delete.objects.len() > MAX_DELETE_KEYS {
        return Err(s3_error!(
            MalformedXML,
            "DeleteObjects takes at most 1000 keys"
        ));
    }
    let bucket = bucket(gateway, &principal, &input.bucket).await?;
    let s = gateway.services();
    let mut deleted = Vec::new();
    let mut errors = Vec::new();
    for ObjectIdentifier {
        key, version_id, ..
    } in input.delete.objects
    {
        if let Err(refused) = refuse_version(version_id.as_deref()) {
            errors.push(delete_error(key, version_id, &refused));
            continue;
        }
        match delete_key(s, &principal, &bucket.root, &key, "s3.delete_objects").await {
            Ok(Deleted::Trashed | Deleted::Nothing) => deleted.push(DeletedObject {
                key: Some(key),
                ..DeletedObject::default()
            }),
            Err(err) => errors.push(delete_error(key, None, &s3_error(&err))),
        }
    }
    let quiet = input.delete.quiet.unwrap_or(false);
    Ok(S3Response::new(DeleteObjectsOutput {
        deleted: (!quiet).then_some(deleted),
        errors: Some(errors),
        ..DeleteObjectsOutput::default()
    }))
}

fn delete_error(key: String, version_id: Option<String>, err: &S3Error) -> Error {
    Error {
        code: Some(err.code().as_str().to_owned()),
        key: Some(key),
        message: err.message().map(str::to_owned),
        version_id,
    }
}

/// The bucket `name` names for the caller: `404 NoSuchBucket` when it does not exist or they
/// cannot read it, never telling the two apart.
pub(crate) async fn bucket(
    gateway: &Routed<'_>,
    principal: &Principal,
    name: &str,
) -> S3Result<Bucket> {
    object_paths::resolve_bucket(gateway.services(), principal, name, Protocol::S3)
        .await
        .map_err(|err| match err.code() {
            ErrorCode::NotFound => S3Error::new(S3ErrorCode::NoSuchBucket),
            _ => s3_error(&err),
        })
}

/// The `ETag` of an object version (decision C10).
pub fn object_etag(version: &Version) -> ETag {
    ETag::Strong(writes::object_etag(version))
}

/// The request body's length: `Content-Length` (the decoded length of an `aws-chunked`
/// body), else the body's own exact length. S3 needs one (`MissingContentLength`).
pub(crate) fn content_length(declared: Option<i64>, body: Option<&StreamingBlob>) -> S3Result<u64> {
    let exact = body.map_or(Some(0), |b| b.remaining_length().exact());
    let len = declared
        .and_then(|n| u64::try_from(n).ok())
        .or_else(|| exact.and_then(|n| u64::try_from(n).ok()));
    len.ok_or_else(|| S3Error::new(S3ErrorCode::MissingContentLength))
}

/// The request body as the upload use cases read it, counted in
/// `rustdrive_upload_bytes_total{interface="s3"}`; an empty one without a body.
pub(crate) fn request_body(body: Option<StreamingBlob>) -> ByteStream {
    match body {
        Some(body) => count_upload(
            Interface::S3,
            Box::pin(
                body.map_err(|e| BlobError::Transport(format!("reading the request body: {e}"))),
            ),
        ),
        None => Box::pin(futures::stream::empty()),
    }
}

/// Verified plaintext (a copied range) as an upload body; retryable failures stay retryable.
pub(crate) fn plaintext_body(body: PlainStream) -> ByteStream {
    Box::pin(body.map_err(|err| {
        if err.code() == ErrorCode::Unavailable {
            BlobError::Transport(err.to_string())
        } else {
            BlobError::InvalidRequest(err.to_string())
        }
    }))
}

/// `x-amz-meta-*` as s3s parsed them: names without the prefix, lowercase.
pub(crate) fn user_metadata(metadata: Option<s3s::dto::Metadata>) -> BTreeMap<String, String> {
    metadata
        .into_iter()
        .flatten()
        .map(|(name, value)| (name.to_ascii_lowercase(), value))
        .collect()
}

/// The `x-amz-tagging` header (`k1=v1&k2=v2`, URL-encoded) as tags, checked like
/// [`check_tags`].
pub(crate) fn parse_tagging(header: Option<&str>) -> S3Result<BTreeMap<String, String>> {
    let mut tags = BTreeMap::new();
    for pair in header
        .unwrap_or_default()
        .split('&')
        .filter(|p| !p.is_empty())
    {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let (key, value) = (url_decode(key)?, url_decode(value)?);
        if tags.insert(key, value).is_some() {
            return Err(s3_error!(InvalidTag, "a tag key appears twice"));
        }
    }
    check_tags(&tags)?;
    Ok(tags)
}

/// S3's tag limits: at most 10 tags, keys of 1 to 128 characters, values of at most 256.
pub(crate) fn check_tags(tags: &BTreeMap<String, String>) -> S3Result<()> {
    if tags.len() > MAX_TAGS {
        return Err(s3_error!(InvalidTag, "an object has at most 10 tags"));
    }
    let valid = tags
        .iter()
        .all(|(k, v)| (1..=128).contains(&k.chars().count()) && v.chars().count() <= 256);
    if valid {
        Ok(())
    } else {
        Err(s3_error!(
            InvalidTag,
            "tag keys have 1 to 128 characters and values at most 256"
        ))
    }
}

/// `application/x-www-form-urlencoded` decoding: `+` is a space, `%XX` a byte, and the bytes
/// must be UTF-8.
fn url_decode(text: &str) -> S3Result<String> {
    let invalid = || s3_error!(InvalidArgument, "the tagging header is not URL-encoded");
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&first, tail)) = rest.split_first() {
        rest = tail;
        match first {
            b'+' => bytes.push(b' '),
            b'%' => {
                let hex = rest.get(..2).ok_or_else(invalid)?;
                let hex = std::str::from_utf8(hex).map_err(|_| invalid())?;
                bytes.push(u8::from_str_radix(hex, 16).map_err(|_| invalid())?);
                rest = &rest[2..];
            }
            other => bytes.push(other),
        }
    }
    String::from_utf8(bytes).map_err(|_| invalid())
}

#[cfg(test)]
mod tests {
    use axum::body::Bytes;

    use super::*;

    #[test]
    fn the_tagging_header_is_url_decoded() {
        let tags = parse_tagging(Some("project=apollo&team=a%2Fb+c&empty=")).unwrap_or_default();
        let expected: BTreeMap<String, String> =
            [("empty", ""), ("project", "apollo"), ("team", "a/b c")]
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect();
        assert_eq!(tags, expected);
        assert!(parse_tagging(None).is_ok_and(|t| t.is_empty()));
    }

    #[test]
    fn malformed_or_excessive_tags_are_refused() {
        for header in ["a=1&a=2", "a=%zz", "a=%2", "=v"] {
            assert!(parse_tagging(Some(header)).is_err(), "{header}");
        }
        let many: Vec<String> = (0..11).map(|i| format!("k{i}=v")).collect();
        assert!(parse_tagging(Some(&many.join("&"))).is_err());
        let long = format!("{}=v", "k".repeat(129));
        assert!(parse_tagging(Some(&long)).is_err());
    }

    #[test]
    fn user_metadata_names_are_lowercase() {
        let mut map = s3s::dto::Metadata::default();
        map.insert("Color".into(), "Blue".into());
        let meta = user_metadata(Some(map));
        assert_eq!(meta.get("color").map(String::as_str), Some("Blue"));
    }

    #[test]
    fn a_body_needs_a_length() {
        assert_eq!(content_length(Some(5), None).ok(), Some(5));
        assert_eq!(content_length(None, None).ok(), Some(0));
        let body = StreamingBlob::from(Bytes::from_static(b"abc"));
        assert_eq!(content_length(None, Some(&body)).ok(), Some(3));
        let piece = Ok::<_, std::io::Error>(Bytes::from_static(b"x"));
        let unknown = StreamingBlob::wrap(futures::stream::iter([piece]));
        let err = content_length(None, Some(&unknown)).err();
        assert_eq!(
            err.map(|e| e.code().clone()),
            Some(S3ErrorCode::MissingContentLength)
        );
    }
}
