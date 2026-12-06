//! Outbound HTTP for webhooks and hook `http-fetch` (phase 5 C5). The one way the server
//! reaches a tenant-chosen URL.
//!
//! The adapter (`crates/adapters/egress`, W2-EGRESS) sends HTTPS only, without user
//! information, checks the tenant allowlist before any DNS lookup, refuses when any resolved
//! address is private, loopback, link-local, multicast, reserved or a metadata address
//! (IPv4-mapped and IPv4-compatible IPv6 judged as IPv4, NAT64 refused), connects only to the
//! checked addresses with SNI set to the host, follows no redirect (a 3xx is a failed attempt),
//! ignores proxy environment variables, times out after `egress.timeout_seconds` and reads at
//! most `egress.max_response_bytes`. Resolved addresses are never returned to tenants: an error
//! names only its class.

use std::fmt;

use async_trait::async_trait;
use bytes::Bytes;
use rustdrive_domain::{BlockClass, EgressAllowlist};

/// The methods hooks and webhooks may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EgressMethod {
    Get,
    Head,
    Post,
    Put,
    Patch,
    Delete,
}

impl EgressMethod {
    pub const ALL: [EgressMethod; 6] = [
        EgressMethod::Get,
        EgressMethod::Head,
        EgressMethod::Post,
        EgressMethod::Put,
        EgressMethod::Patch,
        EgressMethod::Delete,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            EgressMethod::Get => "GET",
            EgressMethod::Head => "HEAD",
            EgressMethod::Post => "POST",
            EgressMethod::Put => "PUT",
            EgressMethod::Patch => "PATCH",
            EgressMethod::Delete => "DELETE",
        }
    }

    /// Case-insensitive.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|m| m.as_str().eq_ignore_ascii_case(value))
    }
}

/// One outbound request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgressRequest {
    /// The tenant's allowlist, checked before DNS.
    pub allowlist: EgressAllowlist,
    pub method: EgressMethod,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

/// Any answer, 3xx and errors included: the caller decides what counts as success.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgressResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

/// Why a request got no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EgressError {
    /// Refused before connecting; never retried by webhooks (`blocked_egress`).
    #[error("the target is blocked ({0})")]
    Blocked(BlockClass),
    #[error("the target did not answer in time")]
    Timeout,
    #[error("the answer is larger than allowed")]
    TooLarge,
    /// Connection, TLS or protocol failure.
    #[error("the target could not be reached")]
    Network,
}

impl EgressError {
    /// The class recorded on a webhook attempt (`webhook_attempts.error_class`).
    pub fn class(self) -> &'static str {
        match self {
            EgressError::Blocked(class) => class.as_str(),
            EgressError::Timeout => "timeout",
            EgressError::TooLarge => "too_large",
            EgressError::Network => "network",
        }
    }
}

#[async_trait]
pub trait EgressClient: Send + Sync + fmt::Debug {
    /// Checks and sends `request`.
    async fn send(&self, request: EgressRequest) -> Result<EgressResponse, EgressError>;

    /// Resolves and checks `url` against the rules and `allowlist` without connecting: a
    /// subscription's target at creation and on every URL change (422 `egress_blocked`).
    async fn check_target(&self, url: &str, allowlist: &EgressAllowlist)
    -> Result<(), EgressError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn methods_parse_in_any_case() {
        for method in EgressMethod::ALL {
            assert_eq!(EgressMethod::parse(method.as_str()), Some(method));
        }
        assert_eq!(EgressMethod::parse("post"), Some(EgressMethod::Post));
        assert_eq!(EgressMethod::parse("CONNECT"), None);
    }

    #[test]
    fn error_classes_name_no_address() {
        let classes: Vec<_> = [
            EgressError::Blocked(BlockClass::PrivateAddress),
            EgressError::Timeout,
            EgressError::TooLarge,
            EgressError::Network,
        ]
        .into_iter()
        .map(EgressError::class)
        .collect();
        assert_eq!(
            classes,
            ["private_address", "timeout", "too_large", "network"]
        );
    }
}
