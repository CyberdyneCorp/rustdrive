//! Resumable uploads over tus 1.0 (`/v1/uploads`).
//!
//! Every chunk but the last must be a multiple of [`TusCapabilities::chunk_multiple`] bytes
//! (decision A7). After an interruption, ask [`Client::upload_offset`] where to continue.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use reqwest::header::{CONTENT_TYPE, HeaderMap, LOCATION};
use reqwest::{Body, Method, RequestBuilder};
use rustdrive_api_types::headers::{self, tus};
use uuid::Uuid;

use crate::client::{Client, header_str};
use crate::content::UploadTarget;
use crate::error::{Error, Result};

/// What the server advertises in answer to `OPTIONS /v1/uploads`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TusCapabilities {
    /// Supported protocol versions, e.g. `["1.0.0"]`.
    pub versions: Vec<String>,
    pub extensions: Vec<String>,
    /// Largest upload in bytes (`Tus-Max-Size`).
    pub max_size: Option<u64>,
    /// Every chunk but the last must be a multiple of this (`Rustdrive-Chunk-Multiple`).
    pub chunk_multiple: Option<u64>,
}

/// A resumable upload to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewUpload {
    pub target: UploadTarget,
    /// Total size in bytes.
    pub length: u64,
    pub mime_type: Option<String>,
}

/// Progress of an upload (`HEAD`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UploadOffset {
    /// Bytes stored so far; send the next chunk from here.
    pub offset: u64,
    pub length: Option<u64>,
}

/// The answer to a stored chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkAck {
    /// The new offset.
    pub offset: u64,
    /// Set after the final chunk: the file the upload created or added a version to.
    pub file_id: Option<Uuid>,
}

impl Client {
    /// `OPTIONS /v1/uploads` (`uploadOptions`).
    pub async fn upload_options(&self) -> Result<TusCapabilities> {
        let headers = self
            .empty(self.request(Method::OPTIONS, &["v1", "uploads"]))
            .await?;
        Ok(TusCapabilities {
            versions: list(&headers, tus::VERSION),
            extensions: list(&headers, tus::EXTENSION),
            max_size: number(&headers, tus::MAX_SIZE),
            chunk_multiple: number(&headers, headers::CHUNK_MULTIPLE),
        })
    }

    /// `POST /v1/uploads` (`createUpload`): start an upload and return its ID.
    pub async fn create_upload(&self, upload: &NewUpload) -> Result<Uuid> {
        let builder = self
            .tus(Method::POST, None)
            .header(tus::UPLOAD_LENGTH, upload.length)
            .header(tus::UPLOAD_METADATA, metadata(upload));
        let headers = self.empty(builder).await?;
        let location = header_str(&headers, LOCATION.as_str())
            .ok_or_else(|| Error::invalid_response(201, "no Location header"))?;
        upload_id(location)
            .ok_or_else(|| Error::invalid_response(201, format!("bad Location {location}")))
    }

    /// `HEAD /v1/uploads/{uploadId}` (`uploadOffset`): where to resume.
    pub async fn upload_offset(&self, upload_id: Uuid) -> Result<UploadOffset> {
        let headers = self.empty(self.tus(Method::HEAD, Some(upload_id))).await?;
        Ok(UploadOffset {
            offset: required_number(&headers, tus::UPLOAD_OFFSET, 200)?,
            length: number(&headers, tus::UPLOAD_LENGTH),
        })
    }

    /// `PATCH /v1/uploads/{uploadId}` (`appendChunk`): store `chunk` at `offset`. A stale
    /// offset fails with 409 `offset_mismatch`.
    pub async fn append_chunk(
        &self,
        upload_id: Uuid,
        offset: u64,
        chunk: impl Into<Body>,
    ) -> Result<ChunkAck> {
        let builder = self
            .tus(Method::PATCH, Some(upload_id))
            .header(tus::UPLOAD_OFFSET, offset)
            .header(CONTENT_TYPE, tus::CHUNK_CONTENT_TYPE)
            .body(chunk);
        let headers = self.empty(builder).await?;
        let file_id = header_str(&headers, headers::FILE_ID)
            .map(str::parse::<Uuid>)
            .transpose()
            .map_err(|e| Error::invalid_response(204, format!("bad file ID: {e}")))?;
        Ok(ChunkAck {
            offset: required_number(&headers, tus::UPLOAD_OFFSET, 204)?,
            file_id,
        })
    }

    /// `DELETE /v1/uploads/{uploadId}` (`terminateUpload`): abort and discard the upload.
    pub async fn terminate_upload(&self, upload_id: Uuid) -> Result<()> {
        self.empty(self.tus(Method::DELETE, Some(upload_id)))
            .await
            .map(drop)
    }

    /// A tus request: every one but `OPTIONS` carries `Tus-Resumable`.
    fn tus(&self, method: Method, upload_id: Option<Uuid>) -> RequestBuilder {
        let builder = match upload_id {
            Some(id) => self.request(
                method,
                &["v1".to_owned(), "uploads".to_owned(), id.to_string()],
            ),
            None => self.request(method, &["v1", "uploads"]),
        };
        builder.header(tus::RESUMABLE, tus::PROTOCOL_VERSION)
    }
}

/// `Upload-Metadata`: comma-separated `key base64(value)` pairs.
fn metadata(upload: &NewUpload) -> String {
    let mut pairs: Vec<(&str, String)> = match &upload.target {
        UploadTarget::NewFile { parent_id, name } => vec![
            (tus::metadata::PARENT_ID, parent_id.to_string()),
            (tus::metadata::NAME, name.clone()),
        ],
        UploadTarget::NewVersion { file_id } => {
            vec![(tus::metadata::FILE_ID, file_id.to_string())]
        }
    };
    if let Some(mime) = &upload.mime_type {
        pairs.push((tus::metadata::MIME_TYPE, mime.clone()));
    }
    pairs
        .iter()
        .map(|(key, value)| format!("{key} {}", STANDARD.encode(value)))
        .collect::<Vec<_>>()
        .join(",")
}

/// The upload ID: the last path segment of the `Location` URL (absolute or relative).
fn upload_id(location: &str) -> Option<Uuid> {
    let path = location.split(['?', '#']).next()?;
    path.trim_end_matches('/').rsplit('/').next()?.parse().ok()
}

fn list(headers: &HeaderMap, name: &str) -> Vec<String> {
    header_str(headers, name)
        .map(|v| v.split(',').map(|s| s.trim().to_owned()).collect())
        .unwrap_or_default()
}

fn number(headers: &HeaderMap, name: &str) -> Option<u64> {
    header_str(headers, name).and_then(|v| v.trim().parse().ok())
}

fn required_number(headers: &HeaderMap, name: &str, status: u16) -> Result<u64> {
    number(headers, name)
        .ok_or_else(|| Error::invalid_response(status, format!("missing or bad {name} header")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_encodes_values_in_base64() {
        let upload = NewUpload {
            target: UploadTarget::NewFile {
                parent_id: Uuid::nil(),
                name: "relatório.pdf".into(),
            },
            length: 10,
            mime_type: Some("application/pdf".into()),
        };
        let encoded = metadata(&upload);
        let pairs: Vec<&str> = encoded.split(',').collect();
        assert_eq!(pairs.len(), 3, "{encoded}");
        assert_eq!(
            pairs[0],
            format!("parentId {}", STANDARD.encode(Uuid::nil().to_string()))
        );
        assert_eq!(
            pairs[1],
            format!("name {}", STANDARD.encode("relatório.pdf"))
        );
        assert_eq!(pairs[2], "mimeType YXBwbGljYXRpb24vcGRm");
    }

    #[test]
    fn metadata_of_a_new_version_names_only_the_file() {
        let upload = NewUpload {
            target: UploadTarget::NewVersion {
                file_id: Uuid::nil(),
            },
            length: 1,
            mime_type: None,
        };
        assert_eq!(
            metadata(&upload),
            format!("fileId {}", STANDARD.encode(Uuid::nil().to_string()))
        );
    }

    #[test]
    fn upload_id_comes_from_the_location_path() {
        let id = Uuid::from_u128(7);
        assert_eq!(upload_id(&format!("/v1/uploads/{id}")), Some(id));
        assert_eq!(
            upload_id(&format!("https://drive.example.com/v1/uploads/{id}/?x=1")),
            Some(id)
        );
        assert_eq!(upload_id("/v1/uploads/not-a-uuid"), None);
    }
}
