//! Multipart uploads (task 2.5, decision C9 of D-4a.6): parts encrypted on arrival under the
//! upload's DEK and staged one object each, completed in order through an internal resumable
//! session, aborted on request or by the `s3.multipart_expiry` singleton
//! (`usecases::s3_multipart`). Any node takes any part: the state is in the database.
//!
//! An upload is its creator's: anyone else, and a request naming another bucket or key than
//! the upload's, gets `404 NoSuchUpload`.
//!
//! Owned by W2-S3-WRITE.

use rustdrive_application::AppError;
use rustdrive_application::ErrorCode;
use rustdrive_application::content::RangeSpec;
use rustdrive_application::credentials::Principal;
use rustdrive_application::ports::{MultipartPart, MultipartUpload as Upload};
use rustdrive_application::usecases::download;
use rustdrive_application::usecases::s3_multipart::{
    self as writes, CompleteError, CompleteMultipart, NewMultipart, NewPart, ObjectMetadata,
    PartsError, RequestedPart, UploadListing, UploadRef, abort_multipart, create_multipart,
    finish_completion, list_parts as parts_of, list_uploads, prepare_completion,
    upload_part_declared as stage_part,
};
use rustdrive_domain::MultipartId;
use s3s::dto::{
    AbortMultipartUploadInput, AbortMultipartUploadOutput, CompleteMultipartUploadInput,
    CompleteMultipartUploadOutput, CopyPartResult, CreateMultipartUploadInput,
    CreateMultipartUploadOutput, ETag, Initiator, ListMultipartUploadsInput,
    ListMultipartUploadsOutput, ListPartsInput, ListPartsOutput, MultipartUpload, Owner, Part,
    Timestamp, UploadPartCopyInput, UploadPartCopyOutput, UploadPartInput, UploadPartOutput,
};
use s3s::{S3Error, S3ErrorCode, S3Request, S3Response, S3Result, s3_error};

use crate::auth;
use crate::service::{Routed, S3Gateway, s3_error};
use crate::unsupported::{names_object_lock, refuse_acl, refuse_object_lock, requested_acl};
use crate::write::{
    bucket, content_length, copy_source, log_metadata_failure, object_etag, parse_tagging,
    plaintext_body, request_body, user_metadata,
};

/// Most parts or uploads one listing returns.
const MAX_LISTED: usize = 1000;

/// `CreateMultipartUpload`: records the upload, with the `x-amz-meta-*` and tagging to apply
/// at completion.
pub async fn create_multipart_upload(
    gateway: &S3Gateway,
    req: S3Request<CreateMultipartUploadInput>,
) -> S3Result<S3Response<CreateMultipartUploadOutput>> {
    let principal = auth::principal(gateway, &req).await?;
    let gateway = &gateway.route(&principal).await?;
    refuse_object_lock(&req, names_object_lock!(req.input))?;
    let input = req.input;
    refuse_acl(requested_acl!(input))?;
    let bucket = bucket(gateway, &principal, &input.bucket).await?;
    let cmd = NewMultipart {
        root: bucket.root,
        key: input.key.clone(),
        mime_type: input.content_type,
        metadata: ObjectMetadata {
            meta: user_metadata(input.metadata),
            tags: parse_tagging(input.tagging.as_deref())?,
        },
        expiry: gateway.settings().multipart_expiry,
    };
    let upload = create_multipart(gateway.services(), &principal, cmd)
        .await
        .map_err(|e| s3_error(&e))?;
    Ok(S3Response::new(CreateMultipartUploadOutput {
        bucket: Some(input.bucket),
        key: Some(input.key),
        upload_id: Some(upload.id.to_string()),
        ..CreateMultipartUploadOutput::default()
    }))
}

/// `UploadPart`: the part encrypted on arrival into its own staging object; a resent part
/// replaces the earlier one.
pub async fn upload_part(
    gateway: &S3Gateway,
    req: S3Request<UploadPartInput>,
) -> S3Result<S3Response<UploadPartOutput>> {
    let principal = auth::principal(gateway, &req).await?;
    let gateway = &gateway.route(&principal).await?;
    let input = req.input;
    // Checked before anything is stored; the body's own length is enforced by s3s. The
    // declared length is also the part's quota fast check.
    let len = content_length(input.content_length, input.body.as_ref())?;
    let upload = upload_ref(
        gateway,
        &principal,
        &input.bucket,
        input.key,
        &input.upload_id,
    )
    .await?;
    let cmd = NewPart {
        upload,
        number: part_number(input.part_number)?,
        body: request_body(input.body),
    };
    let part = stage_part(gateway.services(), &principal, cmd, Some(len))
        .await
        .map_err(|e| upload_error(&e))?;
    Ok(S3Response::new(UploadPartOutput {
        e_tag: Some(ETag::Strong(part.etag)),
        ..UploadPartOutput::default()
    }))
}

/// `UploadPartCopy`: a range (or all) of an existing object's current content as a part.
pub async fn upload_part_copy(
    gateway: &S3Gateway,
    req: S3Request<UploadPartCopyInput>,
) -> S3Result<S3Response<UploadPartCopyOutput>> {
    let principal = auth::principal(gateway, &req).await?;
    let gateway = &gateway.route(&principal).await?;
    let input = req.input;
    let range = input
        .copy_source_range
        .as_deref()
        .map(copy_range)
        .transpose()?;
    let operation = "s3.upload_part_copy";
    let source = copy_source(gateway, &principal, &input.copy_source, operation).await?;
    let upload = upload_ref(
        gateway,
        &principal,
        &input.bucket,
        input.key,
        &input.upload_id,
    )
    .await?;
    let number = part_number(input.part_number)?;
    let s = gateway.services();
    let content = download::locate(s, &principal.ctx, source.id, None)
        .await
        .map_err(|e| s3_error(&e))?;
    let len = match &range {
        Some(range) => within_source(range, content.version.size)?,
        None => content.version.size,
    };
    let opened = download::open(s, &content, range)
        .await
        .map_err(|e| s3_error(&e))?;
    let cmd = NewPart {
        upload,
        number,
        body: plaintext_body(opened.body),
    };
    let part = stage_part(s, &principal, cmd, Some(len))
        .await
        .map_err(|e| upload_error(&e))?;
    Ok(S3Response::new(UploadPartCopyOutput {
        copy_part_result: Some(CopyPartResult {
            e_tag: Some(ETag::Strong(part.etag)),
            last_modified: Some(Timestamp::from(part.created_at)),
            ..CopyPartResult::default()
        }),
        ..UploadPartCopyOutput::default()
    }))
}

/// `CompleteMultipartUpload`: checks the part list (its failures are plain `4xx` answers),
/// then streams the parts in order through the upload use case. Large objects take a while, so
/// that part is a future: s3s sends `200` and keep-alive whitespace until it resolves, and a
/// failure then is an error document in the `200` body, as S3 does.
pub async fn complete_multipart_upload(
    gateway: &S3Gateway,
    req: S3Request<CompleteMultipartUploadInput>,
) -> S3Result<S3Response<CompleteMultipartUploadOutput>> {
    let principal = auth::principal(gateway, &req).await?;
    let gateway = &gateway.route(&principal).await?;
    let input = req.input;
    let upload = upload_ref(
        gateway,
        &principal,
        &input.bucket,
        input.key.clone(),
        &input.upload_id,
    )
    .await?;
    let parts = requested_parts(input.multipart_upload)?;
    let cmd = CompleteMultipart { upload, parts };
    let completion = prepare_completion(gateway.services(), &principal, cmd)
        .await
        .map_err(|e| complete_error(&e))?;
    let (bucket_name, key) = (input.bucket, input.key);
    let services = gateway.tenant_services();
    let future = async move {
        let completed = finish_completion(&services, &principal, completion)
            .await
            .map_err(|e| upload_error(&e))?;
        if let Some(err) = &completed.metadata_error {
            log_metadata_failure(&completed.uploaded, err);
        }
        let uploaded = completed.uploaded;
        Ok(CompleteMultipartUploadOutput {
            bucket: Some(bucket_name),
            key: Some(key),
            e_tag: Some(object_etag(&uploaded.version)),
            ..CompleteMultipartUploadOutput::default()
        })
    };
    Ok(S3Response::new(CompleteMultipartUploadOutput {
        future: Some(Box::pin(future)),
        ..CompleteMultipartUploadOutput::default()
    }))
}

/// `AbortMultipartUpload`: deletes the staged parts and the upload; nothing was created.
pub async fn abort_multipart_upload(
    gateway: &S3Gateway,
    req: S3Request<AbortMultipartUploadInput>,
) -> S3Result<S3Response<AbortMultipartUploadOutput>> {
    let principal = auth::principal(gateway, &req).await?;
    let gateway = &gateway.route(&principal).await?;
    let input = req.input;
    let upload = upload_ref(
        gateway,
        &principal,
        &input.bucket,
        input.key,
        &input.upload_id,
    )
    .await?;
    abort_multipart(gateway.services(), &principal, &upload)
        .await
        .map_err(|e| upload_error(&e))?;
    Ok(S3Response::new(AbortMultipartUploadOutput::default()))
}

/// `ListParts`: the upload's parts by number, up to 1000 a page.
pub async fn list_parts(
    gateway: &S3Gateway,
    req: S3Request<ListPartsInput>,
) -> S3Result<S3Response<ListPartsOutput>> {
    let principal = auth::principal(gateway, &req).await?;
    let gateway = &gateway.route(&principal).await?;
    let input = req.input;
    let upload = upload_ref(
        gateway,
        &principal,
        &input.bucket,
        input.key,
        &input.upload_id,
    )
    .await?;
    let marker = input.part_number_marker.map_or(Ok(0), part_marker)?;
    let max = page_size(input.max_parts);
    let listed = parts_of(gateway.services(), &principal, &upload, marker, max)
        .await
        .map_err(|e| upload_error(&e))?;
    Ok(S3Response::new(ListPartsOutput {
        bucket: Some(input.bucket),
        key: Some(listed.upload.key.clone()),
        upload_id: Some(input.upload_id),
        initiator: Some(initiator(&listed.upload)),
        owner: Some(owner(&listed.upload)),
        part_number_marker: Some(i32::from(marker)),
        next_part_number_marker: listed.next_marker.map(i32::from),
        max_parts: i32::try_from(max).ok(),
        is_truncated: Some(listed.next_marker.is_some()),
        parts: Some(listed.parts.iter().map(part).collect()),
        ..ListPartsOutput::default()
    }))
}

/// `ListMultipartUploads`: the caller's uploads in progress in the bucket, by key then upload
/// ID, up to 1000 a page. Other users' uploads are not listed; `delimiter` is not supported.
pub async fn list_multipart_uploads(
    gateway: &S3Gateway,
    req: S3Request<ListMultipartUploadsInput>,
) -> S3Result<S3Response<ListMultipartUploadsOutput>> {
    let principal = auth::principal(gateway, &req).await?;
    let gateway = &gateway.route(&principal).await?;
    let input = req.input;
    let bucket = bucket(gateway, &principal, &input.bucket).await?;
    let id_marker = input
        .upload_id_marker
        .as_deref()
        .map(|id| {
            id.parse::<MultipartId>()
                .map_err(|_| s3_error!(InvalidArgument))
        })
        .transpose()?;
    let listing = UploadListing {
        prefix: input.prefix.clone().unwrap_or_default(),
        key_marker: input.key_marker.clone(),
        id_marker,
        max: page_size(input.max_uploads),
    };
    let listed = list_uploads(gateway.services(), &principal, &bucket.root, &listing)
        .await
        .map_err(|e| s3_error(&e))?;
    let last = listed.uploads.last().filter(|_| listed.truncated);
    Ok(S3Response::new(ListMultipartUploadsOutput {
        bucket: Some(input.bucket),
        prefix: input.prefix,
        key_marker: input.key_marker,
        upload_id_marker: input.upload_id_marker,
        next_key_marker: last.map(|u| u.key.clone()),
        next_upload_id_marker: last.map(|u| u.id.to_string()),
        max_uploads: i32::try_from(listing.max).ok(),
        is_truncated: Some(listed.truncated),
        uploads: Some(listed.uploads.iter().map(listed_upload).collect()),
        ..ListMultipartUploadsOutput::default()
    }))
}

/// The upload a request names. A malformed upload ID names nothing (`NoSuchUpload`).
async fn upload_ref(
    gateway: &Routed<'_>,
    principal: &Principal,
    bucket_name: &str,
    key: String,
    upload_id: &str,
) -> S3Result<UploadRef> {
    let bucket = bucket(gateway, principal, bucket_name).await?;
    let upload = upload_id
        .parse::<MultipartId>()
        .map_err(|_| S3Error::new(S3ErrorCode::NoSuchUpload))?;
    Ok(UploadRef {
        upload,
        root: bucket.root.id,
        key,
    })
}

fn part_number(number: i32) -> S3Result<u16> {
    u16::try_from(number)
        .ok()
        .filter(|n| (1..=writes::MAX_PART_NUMBER).contains(n))
        .ok_or_else(|| s3_error!(InvalidArgument, "part numbers run from 1 to 10000"))
}

fn part_marker(marker: i32) -> S3Result<u16> {
    u16::try_from(marker).map_err(|_| s3_error!(InvalidArgument, "invalid part number marker"))
}

fn page_size(requested: Option<i32>) -> usize {
    requested
        .and_then(|n| usize::try_from(n).ok())
        .map_or(MAX_LISTED, |n| n.min(MAX_LISTED))
}

/// `x-amz-copy-source-range: bytes=first-last`.
fn copy_range(header: &str) -> S3Result<RangeSpec> {
    let invalid = || {
        s3_error!(
            InvalidArgument,
            "x-amz-copy-source-range is bytes=first-last"
        )
    };
    let (first, last) = header
        .strip_prefix("bytes=")
        .and_then(|r| r.split_once('-'))
        .ok_or_else(invalid)?;
    let start = first.parse().map_err(|_| invalid())?;
    let end_inclusive = last.parse().map_err(|_| invalid())?;
    Ok(RangeSpec::FromTo {
        start,
        end_inclusive,
    })
}

/// A copy range must lie inside the source: unlike a `Range` header, S3 does not shorten it
/// to the object, it answers `InvalidRange` (s3-tests `test_multipart_copy_invalid_range`).
/// Returns the range's length.
fn within_source(range: &RangeSpec, size: u64) -> S3Result<u64> {
    match *range {
        RangeSpec::FromTo {
            start,
            end_inclusive,
        } if start <= end_inclusive && end_inclusive < size => Ok(end_inclusive - start + 1),
        _ => Err(s3_error!(
            InvalidRange,
            "x-amz-copy-source-range must lie within the source object"
        )),
    }
}

/// The client's part list; none is `MalformedXML`.
fn requested_parts(
    upload: Option<s3s::dto::CompletedMultipartUpload>,
) -> S3Result<Vec<RequestedPart>> {
    let parts = upload.and_then(|u| u.parts).unwrap_or_default();
    parts
        .into_iter()
        .map(|p| {
            let number = p.part_number.ok_or_else(|| s3_error!(MalformedXML))?;
            let etag = p.e_tag.ok_or_else(|| s3_error!(MalformedXML))?;
            Ok(RequestedPart {
                number: part_number(number).map_err(|_| s3_error!(InvalidPart))?,
                etag: etag.value().to_owned(),
            })
        })
        .collect()
}

/// A missing upload (or one that is not the caller's) is `NoSuchUpload`.
fn upload_error(err: &AppError) -> S3Error {
    if err.code() == ErrorCode::NotFound {
        S3Error::new(S3ErrorCode::NoSuchUpload)
    } else {
        s3_error(err)
    }
}

fn complete_error(err: &CompleteError) -> S3Error {
    match err {
        CompleteError::Parts(PartsError::Empty) => s3_error!(MalformedXML, "no part is listed"),
        CompleteError::Parts(PartsError::InvalidPart) => s3_error!(InvalidPart),
        CompleteError::Parts(PartsError::InvalidPartOrder) => s3_error!(InvalidPartOrder),
        CompleteError::Parts(PartsError::EntityTooSmall) => s3_error!(EntityTooSmall),
        CompleteError::App(err) => upload_error(err),
    }
}

fn part(part: &MultipartPart) -> Part {
    Part {
        e_tag: Some(ETag::Strong(part.etag.clone())),
        last_modified: Some(Timestamp::from(part.created_at)),
        part_number: Some(i32::from(part.number)),
        size: i64::try_from(part.size).ok(),
        ..Part::default()
    }
}

fn listed_upload(upload: &Upload) -> MultipartUpload {
    MultipartUpload {
        key: Some(upload.key.clone()),
        upload_id: Some(upload.id.to_string()),
        initiated: Some(Timestamp::from(upload.created_at)),
        initiator: Some(initiator(upload)),
        owner: Some(owner(upload)),
        ..MultipartUpload::default()
    }
}

fn initiator(upload: &Upload) -> Initiator {
    Initiator {
        display_name: Some(upload.created_by.as_str().to_owned()),
        id: Some(upload.created_by.as_str().to_owned()),
    }
}

fn owner(upload: &Upload) -> Owner {
    Owner {
        display_name: Some(upload.created_by.as_str().to_owned()),
        id: Some(upload.created_by.as_str().to_owned()),
    }
}
