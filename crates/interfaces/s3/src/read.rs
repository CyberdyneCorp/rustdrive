//! `GetObject` and `HeadObject` (task 2.3): the current version's plaintext, `Range` and the
//! conditional headers, `x-amz-meta-*` from `s3.meta`; a denied read is `403` and audited.
//!
//! Denials (s3-api spec, "Read without permission"): a key whose node, or whose deepest
//! existing folder, the principal may not read (outside a folder-scoped credential's folder,
//! or not readable through `ReBAC`) is `403 AccessDenied`, written to the audit log as
//! `authz.denied`, whether or not the key exists; only a missing key in a folder the principal
//! reads is `404 NoSuchKey`. So the answer never tells a caller whether a key it may not read
//! exists. An undetermined authorization answer stays `503`, never a denial or a read.
//!
//! Conditional headers follow RFC 9110 section 13.2.2: `If-Match`, else
//! `If-Unmodified-Since` (412 `PreconditionFailed`); then `If-None-Match`, else
//! `If-Modified-Since` (304 `NotModified`). Dates compare at whole seconds, as HTTP sends them;
//! `If-Match` compares `ETag`s strongly, `If-None-Match` weakly; a 304 carries the object's
//! `ETag` and `Last-Modified`. `HeadObject` checks a `Range`
//! (416 when unsatisfiable) but answers 200 with the whole object's length.
//!
//! Owned by W2-S3-READ.

use std::pin::Pin;
use std::sync::Mutex;
use std::task::{Context, Poll};

use axum::http::{HeaderMap, HeaderValue, header};
use bytes::Bytes;
use futures::Stream;
use rustdrive_application::content::{PlainStream, RangeSpec};
use rustdrive_application::credentials::Principal;
use rustdrive_application::metrics::{Interface, count_download};
use rustdrive_application::usecases::download::{self, FileContent, Selection};
use rustdrive_application::usecases::metadata::get_metadata;
use rustdrive_application::usecases::object_paths::{self, Bucket, Resolved};
use rustdrive_application::{AppError, ErrorCode, Services};
use rustdrive_domain::{Access, BlobId, Node, NodeKind, Version, VersionId};
use s3s::dto::{
    ETag, ETagCondition, GetObjectInput, GetObjectOutput, HeadObjectInput, HeadObjectOutput,
    Metadata, Range, StreamingBlob, Timestamp, TimestampFormat,
};
use s3s::{S3Error, S3ErrorCode, S3Request, S3Response, S3Result};
use sha2::{Digest, Sha256};

use crate::auth::principal;
use crate::buckets::resolve;
use crate::service::{S3Gateway, s3_error};

/// The `s3.meta` namespace: `x-amz-meta-*` values by name (W2-S3-WRITE writes it).
const META_NAMESPACE: &str = "s3.meta";

/// The `ETag` of a version (decision C10): the hex SHA-256 of its ID and its blob's ID. Stable
/// per version, the same for single and multipart objects, and it reveals no content hash.
pub fn etag(version: VersionId, blob: BlobId) -> ETag {
    let mut hash = Sha256::new();
    hash.update(version.as_uuid().as_bytes());
    hash.update(blob.as_uuid().as_bytes());
    ETag::Strong(hex::encode(hash.finalize()))
}

/// When an object's content last changed: its current version's creation.
pub fn last_modified(node: &Node, version: Option<&Version>) -> Timestamp {
    version.map_or(node.updated_at, |v| v.created_at).into()
}

/// The request's conditional headers.
#[derive(Debug, Default)]
struct Conditions {
    matching: Option<ETagCondition>,
    none_matching: Option<ETagCondition>,
    modified_since: Option<Timestamp>,
    unmodified_since: Option<Timestamp>,
}

/// What both operations ask for.
struct ObjectRequest<'a> {
    bucket: &'a str,
    key: &'a str,
    range: Option<Range>,
    conditions: Conditions,
    operation: &'static str,
}

/// A readable object whose conditions held.
struct Located {
    principal: Principal,
    content: FileContent,
    etag: ETag,
    last_modified: Timestamp,
    range: Option<RangeSpec>,
}

pub async fn get_object(
    gateway: &S3Gateway,
    req: S3Request<GetObjectInput>,
) -> S3Result<S3Response<GetObjectOutput>> {
    let principal = principal(gateway, &req).await?;
    let gateway = &gateway.route(&principal).await?;
    let input = req.input;
    let object = ObjectRequest {
        bucket: &input.bucket,
        key: &input.key,
        range: input.range,
        conditions: Conditions {
            matching: input.if_match.clone(),
            none_matching: input.if_none_match.clone(),
            modified_since: input.if_modified_since.clone(),
            unmodified_since: input.if_unmodified_since.clone(),
        },
        operation: "s3.get_object",
    };
    let services = gateway.services();
    let located = locate(services, principal, object).await?;
    let opened = download::open(services, &located.content, located.range)
        .await
        .map_err(|err| s3_error(&err))?;
    let metadata = user_metadata(services, &located).await?;
    let selection = &opened.selection;
    Ok(S3Response::new(GetObjectOutput {
        body: Some(StreamingBlob::wrap(SyncBody(Mutex::new(count_download(
            Interface::S3,
            opened.body,
        ))))),
        content_length: Some(length(selection)),
        content_range: content_range(selection),
        accept_ranges: Some("bytes".into()),
        content_type: Some(located.content.version.mime_type.clone()),
        e_tag: Some(located.etag),
        last_modified: Some(located.last_modified),
        metadata,
        ..GetObjectOutput::default()
    }))
}

pub async fn head_object(
    gateway: &S3Gateway,
    req: S3Request<HeadObjectInput>,
) -> S3Result<S3Response<HeadObjectOutput>> {
    let principal = principal(gateway, &req).await?;
    let gateway = &gateway.route(&principal).await?;
    let input = req.input;
    let object = ObjectRequest {
        bucket: &input.bucket,
        key: &input.key,
        range: input.range,
        conditions: Conditions {
            matching: input.if_match.clone(),
            none_matching: input.if_none_match.clone(),
            modified_since: input.if_modified_since.clone(),
            unmodified_since: input.if_unmodified_since.clone(),
        },
        operation: "s3.head_object",
    };
    let services = gateway.services();
    let located = locate(services, principal, object).await?;
    // s3s answers HEAD with 200 only, so a satisfiable range changes nothing: on a 200 the
    // length is the whole object's and there is no Content-Range (RFC 9110). An
    // unsatisfiable range is still 416.
    let selection =
        download::select(&located.content, located.range).map_err(|err| s3_error(&err))?;
    let metadata = user_metadata(services, &located).await?;
    Ok(S3Response::new(HeadObjectOutput {
        content_length: Some(i64::try_from(selection.size).unwrap_or(i64::MAX)),
        accept_ranges: Some("bytes".into()),
        content_type: Some(located.content.version.mime_type.clone()),
        e_tag: Some(located.etag),
        last_modified: Some(located.last_modified),
        metadata,
        ..HeadObjectOutput::default()
    }))
}

/// The readable file at the request's key, after its conditions.
async fn locate(
    services: &Services,
    principal: Principal,
    req: ObjectRequest<'_>,
) -> S3Result<Located> {
    let bucket = resolve(services, &principal, req.bucket).await?;
    let node = readable_file(services, &principal, &bucket, req.key, req.operation).await?;
    let content = download::locate(services, &principal.ctx, node.id, None)
        .await
        .map_err(|err| object_error(&err))?;
    let etag = etag(content.version.id, content.version.blob);
    let last_modified = last_modified(&content.node, Some(&content.version));
    evaluate(&req.conditions, &etag, &last_modified)?;
    Ok(Located {
        principal,
        content,
        etag,
        last_modified,
        range: req.range.map(range_spec),
    })
}

/// The file at `key`, which the principal may read. See the module documentation for which
/// answer a denial gets.
async fn readable_file(
    services: &Services,
    principal: &Principal,
    bucket: &Bucket,
    key: &str,
    operation: &'static str,
) -> S3Result<Node> {
    let (node, exists) = deepest_node(services, &bucket.root, key)
        .await
        .map_err(|err| s3_error(&err))?;
    object_paths::authorize(services, principal, &node, Access::Read, operation)
        .await
        .map_err(|err| denied(&err))?;
    if exists && node.kind == NodeKind::File {
        Ok(node)
    } else {
        Err(no_such_key())
    }
}

/// The node at `key` (`true`), or the deepest existing node on its path (`false`): a missing
/// key's parent folder, or the file a key descends through (`file.txt/x`). The caller
/// authorizes that node before answering 404, so a key below a file it may not read is 403
/// like any other.
async fn deepest_node(
    services: &Services,
    root: &Node,
    key: &str,
) -> Result<(Node, bool), AppError> {
    match object_paths::resolve_path(services, root, key).await {
        Ok(Resolved::Found(node)) => return Ok((node, true)),
        Ok(Resolved::Missing { parent, .. }) => return Ok((parent, false)),
        Err(err) if err.code() == ErrorCode::NotFound => {}
        Err(err) => return Err(err),
    }
    // `resolve_path` descended into a file: the longest prefix that resolves is that file.
    let segments: Vec<&str> = key.trim_matches('/').split('/').collect();
    for end in (1..segments.len()).rev() {
        match object_paths::resolve_path(services, root, &segments[..end].join("/")).await {
            Ok(Resolved::Found(node) | Resolved::Missing { parent: node, .. }) => {
                return Ok((node, false));
            }
            Err(err) if err.code() == ErrorCode::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    Ok((root.clone(), false))
}

/// A recorded denial is `403 AccessDenied`; anything else keeps its own answer (`503` stays).
fn denied(err: &AppError) -> S3Error {
    match err.code() {
        ErrorCode::NotFound | ErrorCode::Forbidden => {
            S3Error::with_message(S3ErrorCode::AccessDenied, "Access Denied")
        }
        _ => s3_error(err),
    }
}

/// Errors after access was granted: content that is gone is `NoSuchKey`.
fn object_error(err: &AppError) -> S3Error {
    if err.code() == ErrorCode::NotFound {
        no_such_key()
    } else {
        s3_error(err)
    }
}

fn no_such_key() -> S3Error {
    S3Error::with_message(S3ErrorCode::NoSuchKey, "The specified key does not exist.")
}

/// RFC 9110 section 13.2.2: 412 before 304, and each date header only without its `ETag` one.
fn evaluate(c: &Conditions, tag: &ETag, last_modified: &Timestamp) -> S3Result<()> {
    let modified = seconds(last_modified);
    let unmodified_failed = c
        .unmodified_since
        .as_ref()
        .is_some_and(|since| modified > seconds(since));
    let precondition_failed = match &c.matching {
        Some(cond) => !matches(cond, tag, Comparison::Strong),
        None => unmodified_failed,
    };
    if precondition_failed {
        return Err(S3Error::new(S3ErrorCode::PreconditionFailed));
    }
    let not_modified_since = c
        .modified_since
        .as_ref()
        .is_some_and(|since| modified <= seconds(since));
    let not_modified = match &c.none_matching {
        Some(cond) => matches(cond, tag, Comparison::Weak),
        None => not_modified_since,
    };
    if not_modified {
        return Err(not_modified_error(tag, last_modified));
    }
    Ok(())
}

/// A 304 carries the validators a 200 would have sent (RFC 9110 section 15.4.5), so a cache
/// can refresh its copy: `ETag` and `Last-Modified`.
fn not_modified_error(tag: &ETag, last_modified: &Timestamp) -> S3Error {
    let mut headers = HeaderMap::new();
    if let Ok(value) = tag.to_http_header() {
        headers.insert(header::ETAG, value);
    }
    let mut date = Vec::new();
    if last_modified
        .format(TimestampFormat::HttpDate, &mut date)
        .is_ok()
        && let Ok(value) = HeaderValue::from_bytes(&date)
    {
        headers.insert(header::LAST_MODIFIED, value);
    }
    let mut err = S3Error::new(S3ErrorCode::NotModified);
    err.set_headers(headers);
    err
}

/// RFC 9110 section 8.8.3.2: `If-Match` compares strongly (a weak validator never matches),
/// `If-None-Match` weakly.
#[derive(Clone, Copy)]
enum Comparison {
    Strong,
    Weak,
}

fn matches(cond: &ETagCondition, tag: &ETag, comparison: Comparison) -> bool {
    match cond {
        ETagCondition::Any => true,
        ETagCondition::ETag(presented) => {
            let strong = matches!((presented, tag), (ETag::Strong(_), ETag::Strong(_)));
            let comparable = strong || matches!(comparison, Comparison::Weak);
            comparable && presented.value() == tag.value()
        }
    }
}

fn seconds(at: &Timestamp) -> i64 {
    time::OffsetDateTime::from(at.clone()).unix_timestamp()
}

fn range_spec(range: Range) -> RangeSpec {
    match range {
        Range::Int {
            first,
            last: Some(last),
        } => RangeSpec::FromTo {
            start: first,
            end_inclusive: last,
        },
        Range::Int { first, last: None } => RangeSpec::From { start: first },
        Range::Suffix { length } => RangeSpec::Suffix { len: length },
    }
}

fn length(selection: &Selection) -> i64 {
    i64::try_from(selection.range.end - selection.range.start).unwrap_or(i64::MAX)
}

fn content_range(selection: &Selection) -> Option<String> {
    selection.partial.then(|| {
        let range = &selection.range;
        format!("bytes {}-{}/{}", range.start, range.end - 1, selection.size)
    })
}

/// The object's `x-amz-meta-*` values from `s3.meta`; none when it has no such document.
async fn user_metadata(services: &Services, located: &Located) -> S3Result<Option<Metadata>> {
    let ctx = &located.principal.ctx;
    let node = located.content.node.id;
    let entry = match get_metadata(services, ctx, node, META_NAMESPACE).await {
        Ok(entry) => entry,
        Err(err) if err.code() == ErrorCode::NotFound => return Ok(None),
        Err(err) => return Err(s3_error(&err)),
    };
    let values = entry.doc.as_map().iter().map(|(name, value)| {
        let text = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned);
        (name.clone(), text)
    });
    Ok(Some(values.collect()))
}

/// The application's plaintext stream as s3s needs it (`Sync`): the stream is only ever polled
/// through `&mut`, so the mutex is never contended.
struct SyncBody(Mutex<PlainStream>);

impl Stream for SyncBody {
    type Item = Result<Bytes, AppError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let inner = self
            .get_mut()
            .0
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.as_mut().poll_next(cx)
    }
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;

    fn tag(value: &str) -> ETag {
        ETag::Strong(value.into())
    }

    fn at(t: time::OffsetDateTime) -> Timestamp {
        t.into()
    }

    fn code(result: S3Result<()>) -> Option<S3ErrorCode> {
        result.err().map(|e| e.code().clone())
    }

    #[test]
    fn if_match_wins_over_if_unmodified_since_and_412_comes_before_304() {
        let modified = at(datetime!(2026-12-01 10:00:00.5 UTC));
        let earlier = Some(at(datetime!(2026-11-30 0:00 UTC)));
        let current = tag("abc");
        let only_date = Conditions {
            unmodified_since: earlier.clone(),
            ..Conditions::default()
        };
        let fail = Some(S3ErrorCode::PreconditionFailed);
        assert_eq!(code(evaluate(&only_date, &current, &modified)), fail);
        let matching = Conditions {
            matching: Some(ETagCondition::ETag(tag("abc"))),
            unmodified_since: earlier,
            ..Conditions::default()
        };
        assert_eq!(code(evaluate(&matching, &current, &modified)), None);
        let both = Conditions {
            matching: Some(ETagCondition::ETag(tag("other"))),
            none_matching: Some(ETagCondition::Any),
            ..Conditions::default()
        };
        assert_eq!(code(evaluate(&both, &current, &modified)), fail);
        let weak = Conditions {
            matching: Some(ETagCondition::ETag(ETag::Weak("abc".into()))),
            ..Conditions::default()
        };
        assert_eq!(code(evaluate(&weak, &current, &modified)), fail);
    }

    #[test]
    fn if_none_match_wins_over_if_modified_since_and_dates_compare_by_second() {
        let modified = at(datetime!(2026-12-01 10:00:00.5 UTC));
        let same_second = Some(at(datetime!(2026-12-01 10:00:00 UTC)));
        let current = tag("abc");
        let not_modified = Some(S3ErrorCode::NotModified);
        let date = Conditions {
            modified_since: same_second.clone(),
            ..Conditions::default()
        };
        assert_eq!(code(evaluate(&date, &current, &modified)), not_modified);
        let other_tag = Conditions {
            none_matching: Some(ETagCondition::ETag(tag("old"))),
            modified_since: same_second,
            ..Conditions::default()
        };
        assert_eq!(code(evaluate(&other_tag, &current, &modified)), None);
        let same_tag = Conditions {
            none_matching: Some(ETagCondition::ETag(tag("abc"))),
            ..Conditions::default()
        };
        assert_eq!(code(evaluate(&same_tag, &current, &modified)), not_modified);
        let weak_tag = Conditions {
            none_matching: Some(ETagCondition::ETag(ETag::Weak("abc".into()))),
            ..Conditions::default()
        };
        assert_eq!(code(evaluate(&weak_tag, &current, &modified)), not_modified);
    }

    #[test]
    fn etags_are_stable_per_version_and_differ_between_versions() {
        let v1 = VersionId::from_uuid(uuid::Uuid::from_u128(1));
        let v2 = VersionId::from_uuid(uuid::Uuid::from_u128(2));
        let blob = BlobId::from_uuid(uuid::Uuid::from_u128(3));
        assert_eq!(etag(v1, blob), etag(v1, blob));
        assert_ne!(etag(v1, blob), etag(v2, blob));
        assert_eq!(etag(v1, blob).value().len(), 64);
    }

    #[test]
    fn ranges_map_to_the_application_spec() {
        let closed = range_spec(Range::Int {
            first: 1,
            last: Some(2),
        });
        assert_eq!(
            closed,
            RangeSpec::FromTo {
                start: 1,
                end_inclusive: 2
            }
        );
        let open = range_spec(Range::Int {
            first: 5,
            last: None,
        });
        assert_eq!(open, RangeSpec::From { start: 5 });
        let suffix = range_spec(Range::Suffix { length: 3 });
        assert_eq!(suffix, RangeSpec::Suffix { len: 3 });
    }
}
