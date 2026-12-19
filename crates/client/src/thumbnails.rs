//! Thumbnails: `GET /v1/files/{fileId}/thumbnail` and, through a share link,
//! `GET /v1/s/{token}/thumbnail`. Ask only for files whose `hasThumbnail` is true.
//!
//! The first request queues the job that makes the picture and answers
//! [`Thumbnail::Pending`]; ask again after its `retry_after`. A file without one answers 404
//! `no_thumbnail` ([`ErrorCode::NoThumbnail`](crate::types::ErrorCode::NoThumbnail)).

use std::time::Duration;

use reqwest::header::{IF_NONE_MATCH, RETRY_AFTER};
use reqwest::{Method, Response, StatusCode};
use rustdrive_api_types::links::PublicContentQuery;
use uuid::Uuid;

use crate::client::{Bearer, Client, header_str, token_segment};
use crate::content::ByteStream;
use crate::error::Result;
use crate::files::file_path;
use crate::links::link_password;

/// How long to wait before asking again when the server does not say.
const DEFAULT_RETRY: Duration = Duration::from_secs(1);

/// What a thumbnail request answered.
#[derive(Debug)]
pub enum Thumbnail {
    /// 200: the picture, a JPEG of at most 512 pixels on its longer side. Signed in, its
    /// [`ByteStream::etag`] goes in the next request's `if_none_match`.
    Ready(ByteStream),
    /// 202: being made; ask again after this long.
    Pending { retry_after: Duration },
    /// 304: the picture of `if_none_match` is still current.
    NotModified,
}

impl Thumbnail {
    fn from_response(response: Response, public: bool) -> Self {
        match response.status() {
            StatusCode::ACCEPTED => Self::Pending {
                retry_after: header_str(response.headers(), RETRY_AFTER.as_str())
                    .and_then(|v| v.trim().parse().ok())
                    .map_or(DEFAULT_RETRY, Duration::from_secs),
            },
            StatusCode::NOT_MODIFIED => Self::NotModified,
            _ if public => Self::Ready(ByteStream::public(response)),
            _ => Self::Ready(ByteStream::new(response)),
        }
    }
}

impl Client {
    /// `GET /v1/files/{fileId}/thumbnail` (`getFileThumbnail`): the current version's
    /// thumbnail. With `if_none_match`, [`Thumbnail::NotModified`] while it is unchanged.
    pub async fn file_thumbnail(
        &self,
        file_id: Uuid,
        if_none_match: Option<&str>,
    ) -> Result<Thumbnail> {
        let mut builder = self.request(Method::GET, &file_path(file_id, &["thumbnail"]));
        if let Some(etag) = if_none_match {
            builder = builder.header(IF_NONE_MATCH, etag);
        }
        let response = self.send(builder).await?;
        Ok(Thumbnail::from_response(response, false))
    }

    /// `GET /v1/s/{token}/thumbnail` (`getLinkThumbnail`): the thumbnail of the linked file, or
    /// of `query.node_id` inside the linked folder. Never on a link with a download cap; a view
    /// does not count as a download. Sent without the bearer token.
    pub async fn link_thumbnail(
        &self,
        token: &str,
        password: Option<&str>,
        query: &PublicContentQuery,
    ) -> Result<Thumbnail> {
        let builder = self
            .public_request(
                Method::GET,
                &["v1", "s", token_segment(token)?, "thumbnail"],
                Bearer::Never,
            )
            .query(query);
        let response = self.send_public(link_password(builder, password)?).await?;
        Ok(Thumbnail::from_response(response, true))
    }
}
