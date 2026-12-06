//! DNS resolution behind a trait, so tests can answer a public address first and a private
//! one next (rebinding) without a network.
//!
//! The guard resolves a host once per request and connects only to the addresses it checked;
//! the HTTP client never resolves on its own.

use std::fmt;
use std::io;
use std::net::IpAddr;

use async_trait::async_trait;

/// Turns a host name into addresses.
#[async_trait]
pub trait Resolver: Send + Sync + fmt::Debug {
    /// Every address `host` resolves to; an empty answer counts as unresolvable.
    async fn resolve(&self, host: &str, port: u16) -> io::Result<Vec<IpAddr>>;
}

/// The operating system's resolver (`getaddrinfo` through `tokio::net::lookup_host`).
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemResolver;

#[async_trait]
impl Resolver for SystemResolver {
    async fn resolve(&self, host: &str, port: u16) -> io::Result<Vec<IpAddr>> {
        let addrs = tokio::net::lookup_host((host, port)).await?;
        Ok(addrs.map(|a| a.ip()).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_system_resolver_resolves_localhost() {
        let addrs = SystemResolver.resolve("localhost", 443).await.unwrap();
        assert!(addrs.iter().all(IpAddr::is_loopback), "{addrs:?}");
        assert_ne!(addrs.len(), 0);
    }
}
