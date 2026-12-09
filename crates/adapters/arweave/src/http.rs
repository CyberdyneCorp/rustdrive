//! Every request of the adapter, through the egress guard (decision C9c): an allowlist of
//! exactly the configured gateway and bundler hosts, per-call limits, no redirects followed.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::{StreamExt, stream};
use rustdrive_application::error::AppError;
use rustdrive_application::ports::blob_store::ByteStream;
use rustdrive_application::ports::{
    EgressClient, EgressError, EgressLimits, EgressMethod, EgressResponse, EgressStreamRequest,
};
use rustdrive_domain::{EgressAllowlist, HostPattern};

/// Small calls (prices, statuses, anchors, GraphQL, chunks): 30 s and 1 MiB answers.
pub(crate) const SMALL: EgressLimits = EgressLimits {
    timeout: Duration::from_secs(30),
    max_response_bytes: 1024 * 1024,
};

/// An upload of `len` bytes may take 60 s plus one second per MiB (at least 1 MiB/s).
pub(crate) fn upload_limits(len: u64) -> EgressLimits {
    EgressLimits {
        timeout: Duration::from_secs(60 + len / (1024 * 1024)),
        max_response_bytes: SMALL.max_response_bytes,
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Http {
    egress: Arc<dyn EgressClient>,
    allowlist: EgressAllowlist,
}

/// A configured URL whose host cannot be put on the allowlist.
#[derive(Debug, thiserror::Error)]
#[error("{0} is not an http(s) URL with a host name")]
pub struct InvalidUrl(pub String);

impl Http {
    /// A client allowed to reach exactly the hosts of `urls`.
    pub(crate) fn new(egress: Arc<dyn EgressClient>, urls: &[&str]) -> Result<Self, InvalidUrl> {
        let mut hosts = Vec::new();
        for raw in urls {
            let host = url::Url::parse(raw)
                .ok()
                .filter(|u| matches!(u.scheme(), "http" | "https"))
                .and_then(|u| u.host_str().map(str::to_owned))
                .ok_or_else(|| InvalidUrl((*raw).to_owned()))?;
            let host = host.trim_start_matches('[').trim_end_matches(']');
            hosts.push(HostPattern::parse(host).map_err(|_| InvalidUrl((*raw).to_owned()))?);
        }
        let allowlist = EgressAllowlist::only(hosts).map_err(|_| InvalidUrl(urls.join(", ")))?;
        Ok(Self { egress, allowlist })
    }

    pub(crate) async fn get(&self, url: &str, limits: EgressLimits) -> Result<Answer, AppError> {
        self.send(EgressMethod::Get, url, Vec::new(), Body::empty(), limits)
            .await
    }

    pub(crate) async fn post_json(
        &self,
        url: &str,
        json: &serde_json::Value,
    ) -> Result<Answer, AppError> {
        let bytes = Bytes::from(json.to_string());
        let headers = vec![("content-type".to_owned(), "application/json".to_owned())];
        self.send(EgressMethod::Post, url, headers, Body::bytes(bytes), SMALL)
            .await
    }

    pub(crate) async fn send(
        &self,
        method: EgressMethod,
        url: &str,
        headers: Vec<(String, String)>,
        body: Body,
        limits: EgressLimits,
    ) -> Result<Answer, AppError> {
        self.exchange(method, url, headers, body, limits)
            .await
            .map_err(egress_error)
    }

    /// `send` keeping the egress error, for callers that treat one class apart.
    pub(crate) async fn exchange(
        &self,
        method: EgressMethod,
        url: &str,
        headers: Vec<(String, String)>,
        body: Body,
        limits: EgressLimits,
    ) -> Result<Answer, EgressError> {
        let request = EgressStreamRequest {
            allowlist: self.allowlist.clone(),
            method,
            url: url.to_owned(),
            headers,
            body: body.stream,
            content_length: Some(body.len),
            limits,
        };
        self.egress.send_stream(request).await.map(Answer)
    }
}

/// A request body and its exact length.
pub(crate) struct Body {
    stream: ByteStream,
    len: u64,
}

impl Body {
    pub(crate) fn empty() -> Self {
        Self::bytes(Bytes::new())
    }

    pub(crate) fn bytes(bytes: Bytes) -> Self {
        let len = bytes.len() as u64;
        Self {
            stream: stream::once(async move { Ok(bytes) }).boxed(),
            len,
        }
    }

    pub(crate) fn stream(stream: ByteStream, len: u64) -> Self {
        Self { stream, len }
    }
}

/// An answer, whatever its status.
#[derive(Debug)]
pub(crate) struct Answer(pub EgressResponse);

impl Answer {
    pub(crate) fn status(&self) -> u16 {
        self.0.status
    }

    pub(crate) fn body(&self) -> &[u8] {
        &self.0.body
    }

    /// The answer if its status is 2xx, else `unavailable` naming the status.
    pub(crate) fn success(self, what: &str) -> Result<Self, AppError> {
        if (200..300).contains(&self.0.status) {
            Ok(self)
        } else {
            Err(AppError::unavailable(format!(
                "{what}: the Arweave service answered {}",
                self.0.status
            )))
        }
    }

    pub(crate) fn text(&self) -> Result<&str, AppError> {
        std::str::from_utf8(self.body())
            .map(str::trim)
            .map_err(|_| invalid_answer("the answer is not text"))
    }

    pub(crate) fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T, AppError> {
        serde_json::from_slice(self.body())
            .map_err(|_| invalid_answer("the answer is not the expected JSON"))
    }
}

/// A gateway or bundler that answered something else than the protocol says.
pub(crate) fn invalid_answer(what: &'static str) -> AppError {
    AppError::unavailable(format!(
        "the Arweave service gave an invalid answer: {what}"
    ))
}

/// A refused target is `egress_blocked`; anything else leaves the service unreachable (jobs
/// retry, verification reports `unchecked`).
pub(crate) fn egress_error(err: EgressError) -> AppError {
    match err {
        EgressError::Blocked(class) => AppError::egress_blocked(class),
        EgressError::TooLarge => AppError::unavailable("the Arweave service's answer is too large"),
        EgressError::Timeout | EgressError::Network => {
            AppError::unavailable("the Arweave service could not be reached")
        }
    }
    .with_source(err)
}

#[cfg(test)]
mod tests {
    use rustdrive_application::error::ErrorCode;
    use rustdrive_application::fakes::FakeEgress;
    use rustdrive_domain::BlockClass;

    use super::*;

    #[test]
    fn the_allowlist_holds_exactly_the_configured_hosts() {
        let egress: Arc<dyn EgressClient> = Arc::new(FakeEgress::default());
        let http = Http::new(
            egress.clone(),
            &["https://arweave.net", "https://upload.ardrive.io/v1"],
        )
        .unwrap();
        assert!(http.allowlist.allows("arweave.net"));
        assert!(http.allowlist.allows("upload.ardrive.io"));
        assert!(!http.allowlist.allows("evil.arweave.net"));
        assert!(Http::new(egress.clone(), &["ftp://arweave.net"]).is_err());
        assert!(Http::new(egress, &["not a url"]).is_err());
    }

    #[test]
    fn egress_errors_map_to_blocked_or_unavailable() {
        let blocked = egress_error(EgressError::Blocked(BlockClass::PrivateAddress));
        assert_eq!(blocked.code(), ErrorCode::EgressBlocked);
        for err in [
            EgressError::Timeout,
            EgressError::Network,
            EgressError::TooLarge,
        ] {
            assert_eq!(egress_error(err).code(), ErrorCode::Unavailable);
        }
        let upload = upload_limits(10 * 1024 * 1024);
        assert_eq!(upload.timeout, Duration::from_secs(70));
    }
}
