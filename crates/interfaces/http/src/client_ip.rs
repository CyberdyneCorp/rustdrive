//! The client's IP address, for the per-IP limits of the public routes (wrong link passwords
//! per token and IP, file-request uploads per IP).
//!
//! The peer address comes from the connection ([`crate::serve`] records it). Behind a reverse
//! proxy the peer is the proxy, so when the peer is one of `api.trusted_proxies` the address is
//! taken from `X-Forwarded-For` instead: the right-most entry that is not itself a trusted
//! proxy. Entries left of it were written by the client and are never believed. With no trusted
//! proxies configured the header is ignored.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use axum::extract::{ConnectInfo, Request};
use axum::http::HeaderMap;
use axum::middleware::{self, Next};
pub use ipnet::IpNet;

const FORWARDED_FOR: &str = "x-forwarded-for";

/// The resolved client address, set as a request extension by [`layer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientIp(pub IpAddr);

/// Set by [`layer`] when the peer is one of `api.trusted_proxies`: only then is the request's
/// `traceparent` believed (phase 7, S13).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FromTrustedProxy;

/// Parses one `api.trusted_proxies` entry: a CIDR block or a single address.
pub fn parse_proxy(entry: &str) -> Result<IpNet, String> {
    entry
        .parse::<IpNet>()
        .or_else(|_| entry.parse::<IpAddr>().map(IpNet::from))
        .map_err(|_| format!("invalid trusted proxy {entry:?}: expected an IP address or CIDR"))
}

/// The client address for a request that arrived from `peer`.
pub fn resolve(peer: IpAddr, headers: &HeaderMap, trusted: &[IpNet]) -> IpAddr {
    let is_trusted = |ip: &IpAddr| trusted.iter().any(|net| net.contains(ip));
    if !is_trusted(&peer) {
        return peer;
    }
    let mut client = peer;
    for entry in forwarded_for(headers).rev() {
        let Ok(hop) = entry.parse::<IpAddr>() else {
            break;
        };
        client = hop;
        if !is_trusted(&hop) {
            break;
        }
    }
    client
}

/// Every `X-Forwarded-For` entry, left to right, across repeated headers.
fn forwarded_for(headers: &HeaderMap) -> impl DoubleEndedIterator<Item = &str> {
    headers
        .get_all(FORWARDED_FOR)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .collect::<Vec<_>>()
        .into_iter()
}

/// Adds [`ClientIp`] to every request that has connection info.
pub fn layer(router: Router, trusted: Vec<IpNet>) -> Router {
    let trusted = Arc::new(trusted);
    router.layer(middleware::from_fn(move |request: Request, next: Next| {
        let trusted = trusted.clone();
        async move { next.run(with_client_ip(request, &trusted)).await }
    }))
}

fn with_client_ip(mut request: Request, trusted: &[IpNet]) -> Request {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| addr.ip());
    if let Some(peer) = peer {
        let ip = resolve(peer, request.headers(), trusted);
        request.extensions_mut().insert(ClientIp(ip));
        if trusted.iter().any(|net| net.contains(&peer)) {
            request.extensions_mut().insert(FromTrustedProxy);
        }
    }
    request
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn xff(values: &[&str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for v in values {
            headers.append(FORWARDED_FOR, HeaderValue::from_str(v).unwrap());
        }
        headers
    }

    #[test]
    fn untrusted_peers_are_the_client_whatever_the_header_says() {
        let trusted = [parse_proxy("10.0.0.0/8").unwrap()];
        let headers = xff(&["1.2.3.4"]);
        assert_eq!(
            resolve(ip("203.0.113.9"), &headers, &trusted),
            ip("203.0.113.9")
        );
        assert_eq!(resolve(ip("10.0.0.1"), &headers, &[]), ip("10.0.0.1"));
    }

    #[test]
    fn a_trusted_proxy_yields_the_right_most_untrusted_hop() {
        let trusted = [
            parse_proxy("10.0.0.0/8").unwrap(),
            parse_proxy("192.0.2.7").unwrap(),
        ];
        // The client forged "6.6.6.6"; the real client is the hop the first proxy appended.
        let headers = xff(&["6.6.6.6, 198.51.100.4", "192.0.2.7"]);
        assert_eq!(
            resolve(ip("10.1.2.3"), &headers, &trusted),
            ip("198.51.100.4")
        );
    }

    #[test]
    fn a_garbled_hop_stops_the_walk_at_the_last_good_address() {
        let trusted = [parse_proxy("10.0.0.0/8").unwrap()];
        let headers = xff(&["unknown, 10.0.0.2"]);
        assert_eq!(resolve(ip("10.0.0.1"), &headers, &trusted), ip("10.0.0.2"));
        assert_eq!(
            resolve(ip("10.0.0.1"), &HeaderMap::new(), &trusted),
            ip("10.0.0.1")
        );
    }

    #[test]
    fn only_a_trusted_peer_is_marked_as_a_proxy() {
        let trusted = [parse_proxy("10.0.0.0/8").unwrap()];
        let from = |peer: &str| {
            let mut request = Request::new(axum::body::Body::empty());
            let addr = SocketAddr::new(ip(peer), 443);
            request.extensions_mut().insert(ConnectInfo(addr));
            with_client_ip(request, &trusted)
                .extensions()
                .get::<FromTrustedProxy>()
                .is_some()
        };
        assert!(from("10.1.2.3"));
        assert!(!from("203.0.113.9"));
    }

    #[test]
    fn proxies_parse_as_cidr_or_address() {
        assert!(parse_proxy("10.0.0.0/8").is_ok());
        assert!(parse_proxy("::1").is_ok());
        assert!(parse_proxy("10.0.0.0/33").is_err());
        assert!(parse_proxy("proxy.local").is_err());
    }
}
