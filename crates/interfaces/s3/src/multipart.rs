//! Multipart uploads (task 2.5, decision C9 of D-4a.6): parts encrypted on arrival under the
//! upload's DEK and staged one object each (`MultipartRepo`), completed in order through an
//! internal resumable session, aborted on request or by the `s3.multipart_expiry` singleton.
//!
//! Owned by W2-S3-WRITE.

#![allow(
    clippy::unused_async,
    reason = "the bodies are stubs until their stream lands; the signatures are final (C17)"
)]

use s3s::dto::{
    AbortMultipartUploadInput, AbortMultipartUploadOutput, CompleteMultipartUploadInput,
    CompleteMultipartUploadOutput, CreateMultipartUploadInput, CreateMultipartUploadOutput,
    ListMultipartUploadsInput, ListMultipartUploadsOutput, ListPartsInput, ListPartsOutput,
    UploadPartCopyInput, UploadPartCopyOutput, UploadPartInput, UploadPartOutput,
};
use s3s::{S3Request, S3Response, S3Result};

use crate::service::S3Gateway;
use crate::unsupported::not_implemented;

pub async fn create_multipart_upload(
    _gateway: &S3Gateway,
    _req: S3Request<CreateMultipartUploadInput>,
) -> S3Result<S3Response<CreateMultipartUploadOutput>> {
    Err(not_implemented("CreateMultipartUpload"))
}

pub async fn upload_part(
    _gateway: &S3Gateway,
    _req: S3Request<UploadPartInput>,
) -> S3Result<S3Response<UploadPartOutput>> {
    Err(not_implemented("UploadPart"))
}

pub async fn upload_part_copy(
    _gateway: &S3Gateway,
    _req: S3Request<UploadPartCopyInput>,
) -> S3Result<S3Response<UploadPartCopyOutput>> {
    Err(not_implemented("UploadPartCopy"))
}

pub async fn complete_multipart_upload(
    _gateway: &S3Gateway,
    _req: S3Request<CompleteMultipartUploadInput>,
) -> S3Result<S3Response<CompleteMultipartUploadOutput>> {
    Err(not_implemented("CompleteMultipartUpload"))
}

pub async fn abort_multipart_upload(
    _gateway: &S3Gateway,
    _req: S3Request<AbortMultipartUploadInput>,
) -> S3Result<S3Response<AbortMultipartUploadOutput>> {
    Err(not_implemented("AbortMultipartUpload"))
}

pub async fn list_parts(
    _gateway: &S3Gateway,
    _req: S3Request<ListPartsInput>,
) -> S3Result<S3Response<ListPartsOutput>> {
    Err(not_implemented("ListParts"))
}

pub async fn list_multipart_uploads(
    _gateway: &S3Gateway,
    _req: S3Request<ListMultipartUploadsInput>,
) -> S3Result<S3Response<ListMultipartUploadsOutput>> {
    Err(not_implemented("ListMultipartUploads"))
}
