//! Basic authentication only over TLS (task 3.1, decision C13 of D-4a.6), and the client
//! address for the failure limits (decision C5).
//!
//! Rustdrive listeners speak plain HTTP behind a TLS proxy, so a request counts as TLS only
//! when it arrives from a trusted proxy (`api.trusted_proxies`) that forwarded
//! `X-Forwarded-Proto: https`. With `dav.allow_insecure_http` (development) plain HTTP is
//! accepted too. It fails closed: a request from any other peer, or one whose peer address is
//! unknown, is refused whatever its headers say, before its credentials are read.
//!
//! The client address follows the API's `client_ip` rules: the peer, or behind a trusted proxy
//! the right-most `X-Forwarded-For` hop that is not itself a trusted proxy.

use std::net::{IpAddr, SocketAddr};

use axum::extract::{ConnectInfo, Request};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use ipnet::IpNet;

use crate::handler::DavGateway;

const FORWARDED_PROTO: &str = "x-forwarded-proto";
const FORWARDED_FOR: &str = "x-forwarded-for";

/// `403` for a request that did not come over TLS when plain HTTP is not allowed.
#[allow(
    clippy::result_large_err,
    reason = "the refusal is the response itself, built once per refused request"
)]
pub fn require_tls(gateway: &DavGateway, req: &Request) -> Result<(), Response> {
    if gateway.settings.allow_insecure_http || forwarded_https(gateway.trusted(), req) {
        return Ok(());
    }
    Err((StatusCode::FORBIDDEN, "WebDAV requires HTTPS").into_response())
}

/// Whether a trusted proxy forwarded the request and said the client used HTTPS. The proxy
/// appends its own value, so the last one counts.
fn forwarded_https(trusted: &[IpNet], req: &Request) -> bool {
    let Some(peer) = peer(req) else {
        return false;
    };
    if !is_trusted(trusted, peer) {
        return false;
    }
    last_value(req.headers(), FORWARDED_PROTO).is_some_and(|p| p.eq_ignore_ascii_case("https"))
}

/// The client address of the request, when the peer address is known.
pub fn client_ip(trusted: &[IpNet], req: &Request) -> Option<IpAddr> {
    let peer = peer(req)?;
    if !is_trusted(trusted, peer) {
        return Some(peer);
    }
    let mut client = peer;
    for hop in values(req.headers(), FORWARDED_FOR).rev() {
        let Ok(hop) = hop.parse::<IpAddr>() else {
            break;
        };
        client = hop;
        if !is_trusted(trusted, hop) {
            break;
        }
    }
    Some(client)
}

fn peer(req: &Request) -> Option<IpAddr> {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| addr.ip())
}

fn is_trusted(trusted: &[IpNet], ip: IpAddr) -> bool {
    trusted.iter().any(|net| net.contains(&ip))
}

/// Every comma-separated value of `name`, left to right, across repeated headers.
fn values<'a>(headers: &'a HeaderMap, name: &str) -> impl DoubleEndedIterator<Item = &'a str> {
    headers
        .get_all(name)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .collect::<Vec<_>>()
        .into_iter()
}

fn last_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    values(headers, name).next_back()
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::HeaderValue;

    use super::*;

    fn request(peer: Option<&str>, headers: &[(&'static str, &str)]) -> Request {
        let mut req = Request::new(Body::empty());
        if let Some(peer) = peer {
            let addr = SocketAddr::new(peer.parse().unwrap(), 4000);
            req.extensions_mut().insert(ConnectInfo(addr));
        }
        for (name, value) in headers {
            req.headers_mut()
                .append(*name, HeaderValue::from_str(value).unwrap());
        }
        req
    }

    fn proxies() -> Vec<IpNet> {
        vec!["10.0.0.0/8".parse().unwrap()]
    }

    #[test]
    fn only_a_trusted_proxy_vouches_for_https() {
        let https = [(FORWARDED_PROTO, "https")];
        assert!(forwarded_https(
            &proxies(),
            &request(Some("10.1.2.3"), &https)
        ));
        assert!(
            !forwarded_https(&proxies(), &request(Some("203.0.113.9"), &https)),
            "a forged header from an untrusted peer"
        );
        assert!(!forwarded_https(&[], &request(Some("10.1.2.3"), &https)));
        assert!(!forwarded_https(&proxies(), &request(None, &https)));
        let http = [(FORWARDED_PROTO, "http")];
        assert!(!forwarded_https(
            &proxies(),
            &request(Some("10.1.2.3"), &http)
        ));
        assert!(!forwarded_https(
            &proxies(),
            &request(Some("10.1.2.3"), &[])
        ));
    }

    #[test]
    fn the_proxys_own_value_is_the_last_one() {
        let forged = [(FORWARDED_PROTO, "https, http")];
        assert!(!forwarded_https(
            &proxies(),
            &request(Some("10.1.2.3"), &forged)
        ));
    }

    #[test]
    fn the_client_is_the_right_most_untrusted_hop() {
        let xff = [(FORWARDED_FOR, "6.6.6.6, 198.51.100.4, 10.0.0.9")];
        let ip = client_ip(&proxies(), &request(Some("10.1.2.3"), &xff));
        assert_eq!(ip, Some("198.51.100.4".parse().unwrap()));
        let ip = client_ip(&proxies(), &request(Some("203.0.113.9"), &xff));
        assert_eq!(ip, Some("203.0.113.9".parse().unwrap()), "untrusted peer");
        assert_eq!(client_ip(&proxies(), &request(None, &xff)), None);
    }
}
