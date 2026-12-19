//! Share links: management (`/v1/files/{fileId}/links`, `/v1/links/{linkId}`) and the public
//! side (`/v1/s/{token}`), which never sends the client's bearer token or tenant.
//!
//! Public answers to branch on: 404 `not_found` for an unknown token, 410 `link_gone` for an
//! expired, revoked or exhausted link, 401 `password_required` until the right password is
//! sent, and 429 `rate_limited` after too many wrong passwords, with
//! [`Error::retry_after`](crate::Error::retry_after).

use reqwest::header::HeaderValue;
use reqwest::{Method, RequestBuilder};
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::headers;
use rustdrive_api_types::links::{
    CreateLinkRequest, CreatedShareLink, PublicContentQuery, PublicShare, PublicShareQuery,
    ShareLinkList,
};
use uuid::Uuid;

use crate::client::{Bearer, Client, token_segment};
use crate::content::ByteStream;
use crate::error::{Error, Result};
use crate::files::file_path;

/// Adds `Rustdrive-Link-Password` when a password is given, marked sensitive like the bearer
/// token so it stays out of `Debug` output and HTTP/2 header compression tables.
pub(crate) fn link_password(
    builder: RequestBuilder,
    password: Option<&str>,
) -> Result<RequestBuilder> {
    let Some(password) = password else {
        return Ok(builder);
    };
    let mut value = HeaderValue::from_str(password).map_err(|_| {
        Error::InvalidRequest("a link password must be visible ASCII or spaces".into())
    })?;
    value.set_sensitive(true);
    Ok(builder.header(headers::LINK_PASSWORD, value))
}

impl Client {
    /// `GET /v1/files/{fileId}/links` (`listLinks`). Tokens are never returned here.
    pub async fn list_links(&self, file_id: Uuid, query: &PageQuery) -> Result<ShareLinkList> {
        let builder = self
            .request(Method::GET, &file_path(file_id, &["links"]))
            .query(query);
        self.json(builder).await
    }

    /// `POST /v1/files/{fileId}/links` (`createLink`, needs `manage`): the answer is the only
    /// time the link's token and URL are returned.
    pub async fn create_link(
        &self,
        file_id: Uuid,
        request: &CreateLinkRequest,
    ) -> Result<CreatedShareLink> {
        let builder = self
            .request(Method::POST, &file_path(file_id, &["links"]))
            .json(request);
        self.json(builder).await
    }

    /// `DELETE /v1/links/{linkId}` (`revokeLink`): the link answers 410 from then on.
    pub async fn revoke_link(&self, link_id: Uuid) -> Result<()> {
        let id = link_id.to_string();
        let builder = self.request(Method::DELETE, &["v1", "links", id.as_str()]);
        self.empty(builder).await.map(drop)
    }

    /// `GET /v1/s/{token}` (`openLink`): the linked node, or `query.node_id` inside it, with one
    /// page of children. Sent without the bearer token.
    pub async fn open_link(
        &self,
        token: &str,
        password: Option<&str>,
        query: &PublicShareQuery,
    ) -> Result<PublicShare> {
        let builder = self
            .public_request(
                Method::GET,
                &["v1", "s", token_segment(token)?],
                Bearer::Never,
            )
            .query(query);
        self.json_public(link_password(builder, password)?).await
    }

    /// `GET /v1/s/{token}/content` (`downloadLinkContent`): the linked file, or `query.node_id`
    /// inside the linked folder, streamed. Counts against the link's download cap. Sent without
    /// the bearer token.
    pub async fn download_link_content(
        &self,
        token: &str,
        password: Option<&str>,
        query: &PublicContentQuery,
    ) -> Result<ByteStream> {
        let builder = self
            .public_request(
                Method::GET,
                &["v1", "s", token_segment(token)?, "content"],
                Bearer::Never,
            )
            .query(query);
        let response = self.send_public(link_password(builder, password)?).await?;
        Ok(ByteStream::public(response))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> RequestBuilder {
        reqwest::Client::new().get("http://localhost/v1/s/t")
    }

    #[test]
    fn the_link_password_is_a_sensitive_header() {
        let built = link_password(request(), Some("hunter2"))
            .unwrap()
            .build()
            .unwrap();
        let value = built.headers().get(headers::LINK_PASSWORD).unwrap();
        assert!(value.is_sensitive());
        assert!(!format!("{built:?}").contains("hunter2"), "{built:?}");
    }

    #[test]
    fn no_password_sends_no_header() {
        let built = link_password(request(), None).unwrap().build().unwrap();
        assert!(built.headers().get(headers::LINK_PASSWORD).is_none());
    }

    #[test]
    fn an_invalid_password_is_refused_without_echoing_it() {
        let Err(err) = link_password(request(), Some("bad\nsecret")) else {
            panic!("a newline cannot be sent in a header");
        };
        assert!(matches!(err, Error::InvalidRequest(_)), "{err:?}");
        assert!(!format!("{err} {err:?}").contains("secret"), "{err:?}");
    }
}
