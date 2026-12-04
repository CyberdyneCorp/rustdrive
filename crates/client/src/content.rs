//! File content: the simple upload (`POST /v1/files?uploadType=media`) and downloads
//! (`GET /v1/files/{fileId}/content`), plus the streamed body both downloads and the audit
//! export return.

use std::fmt;

use bytes::Bytes;
use reqwest::header::{CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, HeaderMap, IF_NONE_MATCH};
use reqwest::header::{IF_RANGE, RANGE};
use reqwest::{Body, Method, Response, StatusCode};
use rustdrive_api_types::files::{ContentQuery, File, SimpleUploadQuery, UploadType};
use uuid::Uuid;

use crate::client::{Client, etag, header_str};
use crate::error::{Error, Result};
use crate::files::file_path;

/// Where uploaded content goes: a new file in a folder, or a new version of an existing file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadTarget {
    NewFile { parent_id: Uuid, name: String },
    NewVersion { file_id: Uuid },
}

/// A byte range of a download (`Range: bytes=...`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteRange {
    /// From this offset to the end, e.g. to resume an interrupted download.
    From(u64),
    /// First and last byte, both inclusive.
    Span { first: u64, last: u64 },
    /// The last this many bytes.
    Suffix(u64),
}

impl ByteRange {
    pub fn header_value(self) -> String {
        match self {
            Self::From(first) => format!("bytes={first}-"),
            Self::Span { first, last } => format!("bytes={first}-{last}"),
            Self::Suffix(len) => format!("bytes=-{len}"),
        }
    }
}

/// Optional parts of a download request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DownloadOptions {
    /// A specific version instead of the current one.
    pub version_id: Option<Uuid>,
    pub range: Option<ByteRange>,
    /// Answer 304 (and [`Client::download`] `None`) while the content still has this entity tag.
    pub if_none_match: Option<String>,
    /// Send the range only while the content still has this entity tag; otherwise the whole content.
    pub if_range: Option<String>,
}

/// A streamed response body with its HTTP metadata. Read it chunk by chunk to keep memory
/// bounded, or whole with [`ByteStream::bytes`].
pub struct ByteStream {
    status: StatusCode,
    headers: HeaderMap,
    response: Response,
    /// The request URL holds a public token, so errors while reading the body drop it.
    secret_url: bool,
}

/// Leaves out the response and its URL, which may hold a public token.
impl fmt::Debug for ByteStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ByteStream")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .finish_non_exhaustive()
    }
}

impl ByteStream {
    pub(crate) fn new(response: Response) -> Self {
        Self {
            status: response.status(),
            headers: response.headers().clone(),
            response,
            secret_url: false,
        }
    }

    /// The body of a public token route (`/v1/s/{token}/content`).
    pub(crate) fn public(response: Response) -> Self {
        Self {
            secret_url: true,
            ..Self::new(response)
        }
    }

    /// 206: the body is the requested range, described by [`ByteStream::content_range`].
    pub fn is_partial(&self) -> bool {
        self.status == StatusCode::PARTIAL_CONTENT
    }

    pub fn status(&self) -> u16 {
        self.status.as_u16()
    }

    pub fn etag(&self) -> Option<String> {
        etag(&self.headers)
    }

    /// `Content-Range` of a partial answer, e.g. `bytes 0-99/1000`.
    pub fn content_range(&self) -> Option<&str> {
        header_str(&self.headers, CONTENT_RANGE.as_str())
    }

    pub fn content_type(&self) -> Option<&str> {
        header_str(&self.headers, CONTENT_TYPE.as_str())
    }

    pub fn content_length(&self) -> Option<u64> {
        header_str(&self.headers, CONTENT_LENGTH.as_str()).and_then(|v| v.parse().ok())
    }

    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// The next chunk of the body; `None` at the end.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>> {
        let secret_url = self.secret_url;
        let chunk = self.response.chunk().await;
        chunk.map_err(|e| body_error(e, secret_url))
    }

    /// The whole remaining body.
    pub async fn bytes(self) -> Result<Bytes> {
        let secret_url = self.secret_url;
        let body = self.response.bytes().await;
        body.map_err(|e| body_error(e, secret_url))
    }
}

/// A body read error, without the request URL when it holds a secret.
fn body_error(error: reqwest::Error, secret_url: bool) -> Error {
    let error = Error::from(error);
    if secret_url {
        error.without_url()
    } else {
        error
    }
}

impl Client {
    /// `POST /v1/files?uploadType=media` (`createFile`): upload at most
    /// [`SIMPLE_UPLOAD_MAX_BYTES`](rustdrive_api_types::SIMPLE_UPLOAD_MAX_BYTES) in one request.
    /// Larger files use the resumable upload ([`Client::create_upload`]).
    pub async fn upload_file(
        &self,
        target: &UploadTarget,
        mime_type: &str,
        body: impl Into<Body>,
    ) -> Result<File> {
        let query = simple_upload_query(target);
        let builder = self
            .request(Method::POST, &["v1", "files"])
            .query(&query)
            .header(CONTENT_TYPE, mime_type)
            .body(body);
        self.json(builder).await
    }

    /// `GET /v1/files/{fileId}/content` (`downloadFile`). `None` when `if_none_match` matched
    /// (304).
    pub async fn download(
        &self,
        file_id: Uuid,
        options: &DownloadOptions,
    ) -> Result<Option<ByteStream>> {
        let query = ContentQuery {
            version_id: options.version_id,
        };
        let mut builder = self
            .request(Method::GET, &file_path(file_id, &["content"]))
            .query(&query);
        if let Some(range) = options.range {
            builder = builder.header(RANGE, range.header_value());
        }
        if let Some(etag) = &options.if_none_match {
            builder = builder.header(IF_NONE_MATCH, etag);
        }
        if let Some(etag) = &options.if_range {
            builder = builder.header(IF_RANGE, etag);
        }
        let response = self.send(builder).await?;
        if response.status() == StatusCode::NOT_MODIFIED {
            return Ok(None);
        }
        Ok(Some(ByteStream::new(response)))
    }
}

fn simple_upload_query(target: &UploadTarget) -> SimpleUploadQuery {
    let (parent_id, name, file_id) = match target {
        UploadTarget::NewFile { parent_id, name } => (Some(*parent_id), Some(name.clone()), None),
        UploadTarget::NewVersion { file_id } => (None, None, Some(*file_id)),
    };
    SimpleUploadQuery {
        upload_type: UploadType::Media,
        parent_id,
        name,
        file_id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_header_values() {
        assert_eq!(ByteRange::From(10).header_value(), "bytes=10-");
        assert_eq!(
            ByteRange::Span { first: 0, last: 99 }.header_value(),
            "bytes=0-99"
        );
        assert_eq!(ByteRange::Suffix(500).header_value(), "bytes=-500");
    }

    #[test]
    fn simple_upload_query_sends_either_parent_and_name_or_file() {
        let parent_id = Uuid::from_u128(1);
        let q = simple_upload_query(&UploadTarget::NewFile {
            parent_id,
            name: "a.txt".into(),
        });
        assert_eq!(
            (q.parent_id, q.name.as_deref(), q.file_id),
            (Some(parent_id), Some("a.txt"), None)
        );
        let q = simple_upload_query(&UploadTarget::NewVersion { file_id: parent_id });
        assert_eq!(
            (q.parent_id, q.name, q.file_id),
            (None, None, Some(parent_id))
        );
    }
}
