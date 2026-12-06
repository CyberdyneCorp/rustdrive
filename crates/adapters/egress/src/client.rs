//! `EgressGuard`: checks and sends one request; `check_target` resolves and checks without
//! connecting.
//!
//! A request is checked in this order: URL, scheme and user information, then the tenant
//! allowlist (before DNS), then one resolution through the injected [`Resolver`] with every
//! address checked against [`crate::ranges`]. The request then goes out on a client pinned to
//! exactly the checked addresses (`resolve_to_addrs`), so TLS still sends the host name as SNI
//! and verifies the certificate against it, and the client's own resolver refuses every name.
//! The client ignores proxy variables, follows no redirect and reads at most
//! `max_response_bytes` of the answer. One timeout bounds the whole of `send` (resolution,
//! connection, TLS, request and body) and the whole of `check_target`, so a name server that
//! never answers cannot hold a delivery or a webhook-creating request past it.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Certificate, Client, Method, redirect};
use rustdrive_application::ports::{
    EgressClient, EgressError, EgressMethod, EgressRequest, EgressResponse, EgressStreamRequest,
};
use rustdrive_domain::{BlockClass, EgressAllowlist};

use crate::ranges;
use crate::resolver::{Resolver, SystemResolver};
use crate::target::{Target, TargetHost};

/// Request headers the client sets itself; a caller's value is dropped.
const RESERVED_HEADERS: [&str; 6] = [
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "upgrade",
    "proxy-authorization",
];

/// How the guard behaves (`egress.*`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgressSettings {
    /// Total time for one request, DNS, connection and body included.
    pub timeout: Duration,
    /// Most bytes of an answer's body read; more is [`EgressError::TooLarge`].
    pub max_response_bytes: u64,
    /// Development only: skip the address-range check.
    pub allow_private_targets: bool,
    /// Development only: allow `http://`.
    pub allow_http: bool,
    /// Trust only these PEM roots instead of the platform's (tests with a local CA).
    pub trust_only_pem: Option<Vec<u8>>,
}

impl Default for EgressSettings {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(10),
            max_response_bytes: 1024 * 1024,
            allow_private_targets: false,
            allow_http: false,
            trust_only_pem: None,
        }
    }
}

/// The guard could not be built from its settings.
#[derive(Debug, thiserror::Error)]
#[error("egress guard: {0}")]
pub struct SetupError(String);

/// The `EgressClient` adapter.
#[derive(Debug)]
pub struct EgressGuard {
    settings: EgressSettings,
    resolver: Arc<dyn Resolver>,
    roots: Vec<Certificate>,
    /// Addresses the range check lets through; only unit tests add any, so the SSRF suite can
    /// reach its local TLS server with both development overrides off.
    exempt: Vec<IpAddr>,
}

/// A target that passed every check, with the addresses to connect to.
pub(crate) struct Checked {
    pub(crate) target: Target,
    addrs: Vec<SocketAddr>,
}

impl EgressGuard {
    /// A guard over the system resolver.
    pub fn new(settings: EgressSettings) -> Result<Self, SetupError> {
        let roots = match &settings.trust_only_pem {
            Some(pem) => Certificate::from_pem_bundle(pem)
                .map_err(|e| SetupError(format!("the trusted roots do not parse: {e}")))?,
            None => Vec::new(),
        };
        if settings.trust_only_pem.is_some() && roots.is_empty() {
            return Err(SetupError("no trusted root in the PEM".into()));
        }
        Ok(Self {
            settings,
            resolver: Arc::new(SystemResolver),
            roots,
            exempt: Vec::new(),
        })
    }

    /// Resolves through `resolver` instead of the system's.
    #[must_use]
    pub fn with_resolver(mut self, resolver: Arc<dyn Resolver>) -> Self {
        self.resolver = resolver;
        self
    }

    #[cfg(test)]
    pub(crate) fn exempt_for_tests(mut self, ip: IpAddr) -> Self {
        self.exempt.push(ip);
        self
    }

    /// Every check up to and including the address ranges; connects nowhere.
    pub(crate) async fn check(
        &self,
        url: &str,
        allowlist: &EgressAllowlist,
    ) -> Result<Checked, BlockClass> {
        let target = Target::parse(url, self.settings.allow_http, allowlist)?;
        let port = target.port();
        let ips = match &target.host {
            TargetHost::Ip(ip) => vec![*ip],
            TargetHost::Name(name) => self
                .resolver
                .resolve(name, port)
                .await
                .map_err(|_| BlockClass::Unresolvable)?,
        };
        if ips.is_empty() {
            return Err(BlockClass::Unresolvable);
        }
        if ips.iter().any(|ip| self.is_blocked(*ip)) {
            return Err(BlockClass::PrivateAddress);
        }
        let addrs = ips
            .into_iter()
            .map(|ip| SocketAddr::new(ip, port))
            .collect();
        Ok(Checked { target, addrs })
    }

    fn is_blocked(&self, ip: IpAddr) -> bool {
        !self.settings.allow_private_targets && ranges::is_blocked(ip) && !self.exempt.contains(&ip)
    }

    /// A client that can reach only `checked`'s addresses.
    ///
    /// A new client per request: no connection is reused across tenants or across rebinding,
    /// at the cost of a fresh TLS configuration each time. Revisit with a measurement (for
    /// example a short-lived cache keyed by host and addresses) if dispatch volume needs it.
    pub(crate) fn pinned_client(&self, checked: &Checked) -> Result<Client, EgressError> {
        let mut builder = Client::builder()
            .no_proxy()
            .redirect(redirect::Policy::none())
            .referer(false)
            .user_agent("rustdrive-egress")
            .dns_resolver(Arc::new(RefuseAll));
        if let TargetHost::Name(name) = &checked.target.host {
            builder = builder.resolve_to_addrs(name, &checked.addrs);
        }
        if !self.roots.is_empty() {
            builder = builder.tls_certs_only(self.roots.iter().cloned());
        }
        builder.build().map_err(|_| EgressError::Network)
    }

    /// Reads at most `max_response_bytes` of the body. A HEAD answer has no body, so its
    /// declared length is not judged.
    async fn read_capped(
        &self,
        mut response: reqwest::Response,
        head: bool,
    ) -> Result<Bytes, EgressError> {
        let cap = self.settings.max_response_bytes;
        if !head && response.content_length().is_some_and(|len| len > cap) {
            return Err(EgressError::TooLarge);
        }
        let mut body = BytesMut::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| classify(&e))? {
            if (body.len() + chunk.len()) as u64 > cap {
                return Err(EgressError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body.freeze())
    }

    /// `send` without the overall timeout.
    async fn exchange(&self, request: EgressRequest) -> Result<EgressResponse, EgressError> {
        let checked = self
            .check(&request.url, &request.allowlist)
            .await
            .map_err(EgressError::Blocked)?;
        let headers = request_headers(&request.headers)?;
        let client = self.pinned_client(&checked)?;
        let response = client
            .request(method(request.method), checked.target.url)
            .headers(headers)
            .body(request.body)
            .send()
            .await
            .map_err(|e| classify(&e))?;
        let status = response.status().as_u16();
        let headers = response_headers(response.headers());
        let head = request.method == EgressMethod::Head;
        let body = self.read_capped(response, head).await?;
        Ok(EgressResponse {
            status,
            headers,
            body,
        })
    }

    /// Runs `work` within the configured timeout; running out is [`EgressError::Timeout`].
    async fn bounded<T>(
        &self,
        work: impl Future<Output = Result<T, EgressError>>,
    ) -> Result<T, EgressError> {
        tokio::time::timeout(self.settings.timeout, work)
            .await
            .unwrap_or(Err(EgressError::Timeout))
    }
}

#[async_trait]
impl EgressClient for EgressGuard {
    async fn send(&self, request: EgressRequest) -> Result<EgressResponse, EgressError> {
        self.bounded(self.exchange(request)).await
    }

    async fn check_target(
        &self,
        url: &str,
        allowlist: &EgressAllowlist,
    ) -> Result<(), EgressError> {
        let check = async {
            self.check(url, allowlist)
                .await
                .map(drop)
                .map_err(EgressError::Blocked)
        };
        self.bounded(check).await
    }

    async fn send_stream(
        &self,
        request: EgressStreamRequest,
    ) -> Result<EgressResponse, EgressError> {
        crate::stream::send(self, request).await
    }
}

pub(crate) fn method(method: EgressMethod) -> Method {
    match method {
        EgressMethod::Get => Method::GET,
        EgressMethod::Head => Method::HEAD,
        EgressMethod::Post => Method::POST,
        EgressMethod::Put => Method::PUT,
        EgressMethod::Patch => Method::PATCH,
        EgressMethod::Delete => Method::DELETE,
    }
}

/// The caller's headers without the reserved ones; an invalid name or value is a malformed
/// request (`Blocked(Url)`), refused before anything is resolved or sent.
pub(crate) fn request_headers(headers: &[(String, String)]) -> Result<HeaderMap, EgressError> {
    let malformed = || EgressError::Blocked(BlockClass::Url);
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        let name = HeaderName::try_from(name.as_str()).map_err(|_| malformed())?;
        if RESERVED_HEADERS.contains(&name.as_str()) {
            continue;
        }
        let value = HeaderValue::try_from(value.as_str()).map_err(|_| malformed())?;
        map.append(name, value);
    }
    Ok(map)
}

/// The answer's headers whose values are text.
pub(crate) fn response_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter_map(|(name, value)| Some((name.to_string(), value.to_str().ok()?.to_owned())))
        .collect()
}

pub(crate) fn classify(err: &reqwest::Error) -> EgressError {
    if err.is_timeout() {
        EgressError::Timeout
    } else {
        EgressError::Network
    }
}

/// The pinned client's resolver: every name not pinned is refused, so the client never
/// resolves on its own.
#[derive(Debug)]
struct RefuseAll;

impl reqwest::dns::Resolve for RefuseAll {
    fn resolve(&self, _name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async { Err("egress: names resolve only through the guard".into()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_headers_are_dropped_and_invalid_ones_refused() {
        let headers = [
            ("Host".to_owned(), "internal".to_owned()),
            ("webhook-id".to_owned(), "msg_1".to_owned()),
            ("Content-Length".to_owned(), "3".to_owned()),
        ];
        let map = request_headers(&headers).unwrap();
        assert_eq!(map.len(), 1);
        assert_eq!(map["webhook-id"], "msg_1");
        let bad = [("bad name".to_owned(), "x".to_owned())];
        let err = request_headers(&bad).unwrap_err();
        assert_eq!(err, EgressError::Blocked(BlockClass::Url));
        let bad = [("x".to_owned(), "a\r\nb".to_owned())];
        assert!(request_headers(&bad).is_err());
    }

    #[test]
    fn the_defaults_are_ten_seconds_and_one_mebibyte_with_no_override() {
        let s = EgressSettings::default();
        assert_eq!(s.timeout, Duration::from_secs(10));
        assert_eq!(s.max_response_bytes, 1024 * 1024);
        assert!(!s.allow_private_targets && !s.allow_http && s.trust_only_pem.is_none());
    }

    #[test]
    fn unparsable_roots_are_a_setup_error() {
        let settings = EgressSettings {
            trust_only_pem: Some(b"-----BEGIN CERTIFICATE-----\nnope\n".to_vec()),
            ..EgressSettings::default()
        };
        assert!(EgressGuard::new(settings).is_err());
    }
}
