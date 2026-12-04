//! Upload-only file requests (file-requests spec).
//!
//! A request's token lets its holder read the request's title, instructions and limits and
//! upload into it, nothing else. The rules here are pure: the use case passes the size and the
//! content-sniffed MIME type of an upload, and the request's running totals.

use crate::Timestamp;
use crate::ids::{DriveId, FileRequestId, NodeId, ReceiptId, SubjectId, TenantId};
use crate::link::TokenHash;

/// A file request (a row of `file_requests`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRequest {
    pub id: FileRequestId,
    pub tenant: TenantId,
    pub drive: DriveId,
    /// Uploads land in per-uploader subfolders of this folder.
    pub folder: NodeId,
    pub title: String,
    pub instructions: Option<String>,
    pub limits: UploadLimits,
    pub require_sign_in: bool,
    pub token_hash: TokenHash,
    pub expires_at: Option<Timestamp>,
    pub closed_at: Option<Timestamp>,
    /// Accepted uploads so far, and their total size.
    pub uploads: u32,
    pub bytes: u64,
    pub created_by: SubjectId,
    pub created_at: Timestamp,
}

/// The limits a request sets on its uploads. `None` is unlimited (the deployment's
/// `file_requests.*` caps still apply).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UploadLimits {
    pub max_file_bytes: Option<u64>,
    pub max_files: Option<u32>,
    pub max_total_bytes: Option<u64>,
    /// Allowed MIME types, e.g. `application/pdf` or `image/*`; empty allows any type.
    pub allowed_mime_types: Vec<String>,
}

/// Why a request no longer accepts uploads (410).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RequestGone {
    Expired,
    Closed,
}

/// Why one upload is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UploadRefused {
    /// 413: larger than `max_file_bytes`.
    FileTooLarge,
    /// 413: the request already holds `max_files` uploads.
    TooManyFiles,
    /// 413: the request's total would exceed `max_total_bytes`.
    TotalTooLarge,
    /// 415: the sniffed content type is not allowed.
    TypeNotAllowed,
}

impl FileRequest {
    /// Whether the request still accepts uploads at `now`.
    pub fn open_at(&self, now: Timestamp) -> Result<(), RequestGone> {
        if self.closed_at.is_some() {
            return Err(RequestGone::Closed);
        }
        if self.expires_at.is_some_and(|at| at <= now) {
            return Err(RequestGone::Expired);
        }
        Ok(())
    }

    /// Whether an upload of `size` bytes whose content sniffs as `mime` fits the request.
    pub fn accepts(&self, size: u64, mime: &str) -> Result<(), UploadRefused> {
        let limits = &self.limits;
        if limits.max_file_bytes.is_some_and(|max| size > max) {
            return Err(UploadRefused::FileTooLarge);
        }
        if limits.max_files.is_some_and(|max| self.uploads >= max) {
            return Err(UploadRefused::TooManyFiles);
        }
        let total = self.bytes.saturating_add(size);
        if limits.max_total_bytes.is_some_and(|max| total > max) {
            return Err(UploadRefused::TotalTooLarge);
        }
        if !limits.allows_type(mime) {
            return Err(UploadRefused::TypeNotAllowed);
        }
        Ok(())
    }
}

impl UploadLimits {
    /// Whether `mime` matches the allow-list: an exact type or a `type/*` wildcard.
    pub fn allows_type(&self, mime: &str) -> bool {
        let mime = mime.trim().to_ascii_lowercase();
        self.allowed_mime_types.is_empty()
            || self
                .allowed_mime_types
                .iter()
                .any(|allowed| mime_matches(&allowed.to_ascii_lowercase(), &mime))
    }
}

fn mime_matches(allowed: &str, mime: &str) -> bool {
    match allowed.strip_suffix("/*") {
        Some(major) => mime.split('/').next() == Some(major),
        None => allowed == mime,
    }
}

/// One accepted upload (a row of `file_request_uploads`). The receipt is all the uploader sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestUpload {
    pub id: ReceiptId,
    pub tenant: TenantId,
    pub request: FileRequestId,
    /// The created file; it stays quarantined until the virus scan passes (decision B9).
    pub node: NodeId,
    /// The signed-in uploader's identity, or the name an anonymous uploader gave.
    pub uploader_name: String,
    /// `None` for anonymous uploads, which are shown as unverified.
    pub uploader: Option<SubjectId>,
    pub size: u64,
    pub received_at: Timestamp,
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::Duration;
    use uuid::Uuid;

    fn request(limits: UploadLimits) -> FileRequest {
        FileRequest {
            id: FileRequestId::from_uuid(Uuid::from_u128(1)),
            tenant: TenantId::from_uuid(Uuid::from_u128(0xA)),
            drive: DriveId::from_uuid(Uuid::from_u128(2)),
            folder: NodeId::from_uuid(Uuid::from_u128(3)),
            title: "Invoices".into(),
            instructions: None,
            limits,
            require_sign_in: false,
            token_hash: TokenHash([0; 32]),
            expires_at: None,
            closed_at: None,
            uploads: 0,
            bytes: 0,
            created_by: SubjectId::new("owner"),
            created_at: Timestamp::UNIX_EPOCH,
        }
    }

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn closed_and_expired_requests_are_gone() {
        let now = Timestamp::UNIX_EPOCH + Duration::days(1);
        let mut r = request(UploadLimits::default());
        assert_eq!(r.open_at(now), Ok(()));
        r.expires_at = Some(now);
        assert_eq!(r.open_at(now), Err(RequestGone::Expired));
        r.closed_at = Some(now);
        assert_eq!(r.open_at(now), Err(RequestGone::Closed));
    }

    #[test]
    fn each_limit_is_enforced() {
        let mut r = request(UploadLimits {
            max_file_bytes: Some(50 * MIB),
            max_files: Some(10),
            max_total_bytes: Some(100 * MIB),
            allowed_mime_types: vec!["application/pdf".into()],
        });
        assert_eq!(r.accepts(2 * MIB, "application/pdf"), Ok(()));
        assert_eq!(
            r.accepts(60 * MIB, "application/pdf"),
            Err(UploadRefused::FileTooLarge)
        );
        assert_eq!(
            r.accepts(MIB, "application/x-msdownload"),
            Err(UploadRefused::TypeNotAllowed)
        );
        r.bytes = 99 * MIB;
        assert_eq!(
            r.accepts(2 * MIB, "application/pdf"),
            Err(UploadRefused::TotalTooLarge)
        );
        r.uploads = 10;
        assert_eq!(
            r.accepts(MIB, "application/pdf"),
            Err(UploadRefused::TooManyFiles)
        );
    }

    #[test]
    fn mime_wildcards_match_the_major_type() {
        let limits = UploadLimits {
            allowed_mime_types: vec!["image/*".into(), "Application/PDF".into()],
            ..UploadLimits::default()
        };
        assert!(limits.allows_type("image/png"));
        assert!(limits.allows_type("application/pdf"));
        assert!(!limits.allows_type("imagex/png"));
        assert!(!limits.allows_type("text/plain"));
        assert!(UploadLimits::default().allows_type("anything/at-all"));
    }
}
