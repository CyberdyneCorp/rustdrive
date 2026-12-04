//! Maps SDK errors onto the port's typed `BlobError`.

use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use rustdrive_application::BlobError;

const PERMISSION_CODES: &[&str] = &[
    "AccessDenied",
    "InvalidAccessKeyId",
    "SignatureDoesNotMatch",
    "InvalidToken",
    "ExpiredToken",
];

/// Whether a create-bucket error means the caller already owns the bucket.
pub(crate) fn is_already_owned(code: Option<&str>) -> bool {
    matches!(code, Some("BucketAlreadyOwnedByYou"))
}

/// Classifies an S3 error code and HTTP status. Kept separate from the SDK types so it can be
/// unit-tested.
pub(crate) fn classify(code: Option<&str>, status: Option<u16>, message: String) -> BlobError {
    match (code, status) {
        (Some("NoSuchUpload"), _) => BlobError::UploadNotFound,
        (Some("NoSuchKey" | "NotFound"), _) | (None, Some(404)) => BlobError::NotFound,
        (Some("InvalidRange"), _) | (_, Some(416)) => BlobError::RangeNotSatisfiable,
        (Some(c), _) if PERMISSION_CODES.contains(&c) => BlobError::Permission(c.to_owned()),
        (_, Some(401 | 403)) => BlobError::Permission(code.unwrap_or("Forbidden").to_owned()),
        (Some("InvalidPart" | "InvalidPartOrder" | "EntityTooSmall"), _) => {
            BlobError::InvalidRequest(message)
        }
        _ => BlobError::Transport(message),
    }
}

#[allow(
    clippy::needless_pass_by_value,
    reason = "takes ownership so call sites can write `.map_err(map_err)`"
)]
pub(crate) fn map_err<E, R>(err: SdkError<E, R>) -> BlobError
where
    E: ProvideErrorMetadata + std::error::Error + 'static,
    R: std::fmt::Debug + HttpStatus,
{
    let status = err.raw_response().map(HttpStatus::status_code);
    let code = err.code().map(str::to_owned);
    let message = match &err {
        SdkError::ServiceError(e) => format!(
            "{}: {}",
            code.as_deref().unwrap_or("ServiceError"),
            e.err().message().unwrap_or("")
        ),
        other => format!("{other}"),
    };
    classify(code.as_deref(), status, message)
}

/// The HTTP status of a raw SDK response.
pub(crate) trait HttpStatus {
    fn status_code(&self) -> u16;
}

impl HttpStatus for aws_sdk_s3::config::http::HttpResponse {
    fn status_code(&self) -> u16 {
        self.status().as_u16()
    }
}

#[cfg(test)]
mod tests {
    use super::{classify, is_already_owned};

    // Regression: parallel callers of ensure_bucket raced on MinIO and failed with
    // BucketAlreadyOwnedByYou. That code means success; BucketAlreadyExists (someone else's) does not.
    #[test]
    fn already_owned_bucket_counts_as_created() {
        assert!(is_already_owned(Some("BucketAlreadyOwnedByYou")));
        assert!(!is_already_owned(Some("BucketAlreadyExists")));
        assert!(!is_already_owned(None));
    }
    use rustdrive_application::BlobError;

    #[test]
    fn maps_not_found_and_range() {
        let m = String::new;
        assert!(matches!(
            classify(Some("NoSuchKey"), Some(404), m()),
            BlobError::NotFound
        ));
        assert!(matches!(
            classify(None, Some(404), m()),
            BlobError::NotFound
        ));
        assert!(matches!(
            classify(Some("InvalidRange"), Some(416), m()),
            BlobError::RangeNotSatisfiable
        ));
        assert!(matches!(
            classify(Some("NoSuchUpload"), Some(404), m()),
            BlobError::UploadNotFound
        ));
    }

    #[test]
    fn maps_permission_and_transport() {
        let m = String::new;
        assert!(matches!(
            classify(Some("InvalidAccessKeyId"), Some(403), m()),
            BlobError::Permission(_)
        ));
        assert!(matches!(
            classify(None, Some(403), m()),
            BlobError::Permission(_)
        ));
        assert!(matches!(
            classify(None, Some(500), m()),
            BlobError::Transport(_)
        ));
        assert!(matches!(classify(None, None, m()), BlobError::Transport(_)));
    }
}
