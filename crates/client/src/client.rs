//! The [`Client`] and the request plumbing every endpoint module shares.

use std::fmt;

use reqwest::header::{ETAG, HeaderMap, IF_MATCH};
use reqwest::{Method, RequestBuilder, Response, StatusCode, Url};
use rustdrive_api_types::headers;
use serde::de::DeserializeOwned;

use crate::consistency::ConsistencyToken;
use crate::error::{Error, Result};

/// A Rustdrive API client. Cheap to clone; clones share the connection pool and the
/// consistency token (read-your-writes with read replicas).
///
/// ```no_run
/// # async fn run() -> rustdrive_client::Result<()> {
/// use rustdrive_client::Client;
/// let client = Client::new("https://drive.example.com")?.with_token("access-token");
/// let drives = client.list_drives(&Default::default()).await?;
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base: Url,
    token: Option<String>,
    tenant: Option<String>,
    consistency: ConsistencyToken,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("base", &self.base.as_str())
            .field("token", &self.token.as_ref().map(|_| "[redacted]"))
            .field("tenant", &self.tenant)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// A client for the server at `base_url` (scheme, host and an optional path prefix).
    pub fn new(base_url: &str) -> Result<Self> {
        Self::with_http(reqwest::Client::new(), base_url)
    }

    /// Like [`Client::new`], with a preconfigured `reqwest` client (timeouts, proxies, TLS).
    pub fn with_http(http: reqwest::Client, base_url: &str) -> Result<Self> {
        let base = Url::parse(base_url).map_err(|e| Error::InvalidRequest(e.to_string()))?;
        if base.cannot_be_a_base() {
            return Err(Error::InvalidRequest(format!(
                "{base_url} cannot be a base URL"
            )));
        }
        Ok(Self {
            http,
            base,
            token: None,
            tenant: None,
            consistency: ConsistencyToken::default(),
        })
    }

    /// Sends `Authorization: Bearer <token>` on every request.
    #[must_use]
    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    /// Selects another organization from the token's `orgs` claim (`X-Rustdrive-Tenant`).
    #[must_use]
    pub fn with_tenant(mut self, tenant: impl Into<String>) -> Self {
        self.tenant = Some(tenant.into());
        self
    }

    /// The URL of an API path given as raw segments; each segment is percent-encoded.
    pub(crate) fn url<S: AsRef<str>>(&self, segments: &[S]) -> Url {
        let mut url = self.base.clone();
        // `new` rejected URLs that cannot be a base, so the segments are always available.
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty().extend(segments);
        }
        url
    }

    /// The last `X-Rustdrive-Consistency` token received (the greatest), sent on every
    /// request. `None` until a server with a read replica answers a write.
    pub fn consistency_token(&self) -> Option<String> {
        self.consistency.current()
    }

    /// A request with the credentials, tenant and consistency token applied.
    pub(crate) fn request<S: AsRef<str>>(&self, method: Method, segments: &[S]) -> RequestBuilder {
        let mut builder = self.http.request(method, self.url(segments));
        if let Some(token) = &self.token {
            builder = builder.bearer_auth(token);
        }
        if let Some(tenant) = &self.tenant {
            builder = builder.header(headers::TENANT, tenant);
        }
        if let Some(position) = self.consistency.current() {
            builder = builder.header(headers::CONSISTENCY, position);
        }
        builder
    }

    /// A request to a public token route (`/v1/s/...`, `/v1/r/...`): the token in the path is
    /// the credential, so the tenant header is never sent, and the bearer token only when
    /// `bearer` says so (an optional sign-in on `/v1/r`).
    pub(crate) fn public_request(
        &self,
        method: Method,
        segments: &[&str],
        bearer: Bearer,
    ) -> RequestBuilder {
        let builder = self.http.request(method, self.url(segments));
        match (&self.token, bearer) {
            (Some(token), Bearer::IfSet) => builder.bearer_auth(token),
            _ => builder,
        }
    }

    /// Sends a public token request. Transport errors lose their URL, which holds the token.
    pub(crate) async fn send_public(&self, builder: RequestBuilder) -> Result<Response> {
        self.send(builder).await.map_err(Error::without_url)
    }

    /// Sends a public token request and decodes the JSON answer, like [`Client::send_public`].
    pub(crate) async fn json_public<T: DeserializeOwned>(
        &self,
        builder: RequestBuilder,
    ) -> Result<T> {
        decode(self.send_public(builder).await?)
            .await
            .map_err(Error::without_url)
    }

    /// Sends the request; a status other than 2xx or 304 becomes an [`Error`].
    pub(crate) async fn send(&self, builder: RequestBuilder) -> Result<Response> {
        let response = builder.send().await?;
        self.consistency.observe(response.headers());
        let status = response.status();
        if status.is_success() || status == StatusCode::NOT_MODIFIED {
            Ok(response)
        } else {
            Err(Error::from_response(response).await)
        }
    }

    /// Sends the request and decodes the JSON answer.
    pub(crate) async fn json<T: DeserializeOwned>(&self, builder: RequestBuilder) -> Result<T> {
        decode(self.send(builder).await?).await
    }

    /// Sends a request whose success answer has no body worth reading.
    pub(crate) async fn empty(&self, builder: RequestBuilder) -> Result<HeaderMap> {
        let response = self.send(builder).await?;
        Ok(response.headers().clone())
    }
}

/// Whether a public token request carries the client's bearer token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bearer {
    /// Never (`/v1/s`: a share link is anonymous).
    Never,
    /// When the client has one (`/v1/r`: a signed-in uploader is named from their identity).
    IfSet,
}

/// A public token as a path segment. URL building drops `.` and `..` segments, so those (and
/// the empty string) would silently address another path; they are refused without a request.
pub(crate) fn token_segment(token: &str) -> Result<&str> {
    if matches!(token, "" | "." | "..") {
        return Err(Error::InvalidRequest(
            "a public token cannot be empty, `.` or `..`".into(),
        ));
    }
    Ok(token)
}

/// Decodes a JSON success body.
pub(crate) async fn decode<T: DeserializeOwned>(response: Response) -> Result<T> {
    let status = response.status().as_u16();
    let body = response.bytes().await?;
    serde_json::from_slice(&body).map_err(|e| Error::invalid_response(status, e.to_string()))
}

/// Adds `If-Match` when an entity tag is given.
pub(crate) fn if_match(builder: RequestBuilder, etag: Option<&str>) -> RequestBuilder {
    match etag {
        Some(etag) => builder.header(IF_MATCH, etag),
        None => builder,
    }
}

/// Adds `Idempotency-Key` when a key is given.
pub(crate) fn idempotency_key(builder: RequestBuilder, key: Option<&str>) -> RequestBuilder {
    match key {
        Some(key) => builder.header(headers::IDEMPOTENCY_KEY, key),
        None => builder,
    }
}

/// A header's value as text, if present and visible ASCII.
pub(crate) fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// The `ETag` of an answer.
pub(crate) fn etag(headers: &HeaderMap) -> Option<String> {
    header_str(headers, ETAG.as_str()).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_keeps_the_base_path_and_encodes_segments() {
        let client = Client::new("http://localhost:8080/api/").unwrap();
        let url = client.url(&["v1", "drives", "d", "members", "user/with space"]);
        assert_eq!(
            url.as_str(),
            "http://localhost:8080/api/v1/drives/d/members/user%2Fwith%20space"
        );
        let bare = Client::new("http://localhost:8080").unwrap();
        assert_eq!(
            bare.url(&["v1", "files"]).as_str(),
            "http://localhost:8080/v1/files"
        );
    }

    #[test]
    fn rejects_urls_that_cannot_carry_paths() {
        assert!(matches!(
            Client::new("mailto:ops@example.com"),
            Err(Error::InvalidRequest(_))
        ));
        assert!(matches!(
            Client::new("not a url"),
            Err(Error::InvalidRequest(_))
        ));
    }

    #[test]
    fn dot_segments_are_not_public_tokens() {
        for token in ["", ".", ".."] {
            assert!(matches!(
                token_segment(token),
                Err(Error::InvalidRequest(_))
            ));
        }
        assert_eq!(token_segment("...").unwrap(), "...");
        let client = Client::new("http://localhost").unwrap();
        assert_eq!(
            client.url(&["v1", "r", "a/b?c", "uploads"]).path(),
            "/v1/r/a%2Fb%3Fc/uploads"
        );
    }

    #[test]
    fn debug_redacts_the_token() {
        let client = Client::new("http://localhost")
            .unwrap()
            .with_token("secret-token");
        let debug = format!("{client:?}");
        assert!(!debug.contains("secret-token"), "{debug}");
        assert!(debug.contains("[redacted]"));
    }
}
