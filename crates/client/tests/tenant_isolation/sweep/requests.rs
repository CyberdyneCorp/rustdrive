//! File requests: A's folder and request are 404 to an outsider, and a token that resolves to
//! nothing is 404 on both public routes. A's own request token is a public credential by
//! design (anyone holding it may upload), so the sweep does not aim it.

use rustdrive_client::types::PageQuery;
use rustdrive_client::types::file_requests::{
    CreateFileRequestRequest, RequestUploadQuery, UpdateFileRequestRequest,
};

use super::{Attacker, Case, not_found};
use crate::tenant_a::TenantA;

/// A well-formed public token that resolves to nothing (32 bytes, base64url).
const UNKNOWN_TOKEN: &str = "KioqKioqKioqKioqKioqKioqKioqKioqKioqKioqKio";

impl Attacker {
    pub(super) async fn requests(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let probe = CreateFileRequestRequest {
            title: "probe".into(),
            ..CreateFileRequestRequest::default()
        };
        let close = UpdateFileRequestRequest {
            closed: Some(true),
            ..UpdateFileRequestRequest::default()
        };
        let upload = RequestUploadQuery {
            name: "probe.txt".into(),
            uploader_name: Some("x".into()),
        };
        vec![
            not_found(
                "listFileRequests",
                "A's folder",
                c.list_file_requests(a.folder, &PageQuery::default()).await,
            ),
            not_found(
                "createFileRequest",
                "A's folder",
                c.create_file_request(a.folder, &probe).await,
            ),
            not_found(
                "updateFileRequest",
                "A's request",
                c.update_file_request(a.request, &close).await,
            ),
            not_found(
                "deleteFileRequest",
                "A's request",
                c.delete_file_request(a.request).await,
            ),
            not_found(
                "openFileRequest",
                "unknown token",
                c.open_file_request(UNKNOWN_TOKEN).await,
            ),
            not_found(
                "uploadToFileRequest",
                "unknown token",
                c.upload_to_file_request(UNKNOWN_TOKEN, &upload, "probe")
                    .await,
            ),
        ]
    }
}
