//! The SSRF suite over a local TLS server and a scripted resolver. Every refusal test is named
//! `ssrf_*` and runs with both development overrides off; the only concession is
//! [`EgressGuard::exempt_for_tests`], which lets exactly the test server's loopback address
//! through where a test needs a reachable target.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod server;
mod ssrf;
mod stream;
mod transport;

use std::collections::VecDeque;
use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use rustdrive_application::ports::{EgressMethod, EgressRequest};
use rustdrive_domain::EgressAllowlist;

use crate::client::{EgressGuard, EgressSettings};
use crate::resolver::Resolver;

pub const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// Answers each lookup with the next scripted answer, repeating the last; counts lookups.
#[derive(Debug)]
pub struct Scripted {
    answers: Mutex<VecDeque<io::Result<Vec<IpAddr>>>>,
    last: Mutex<Option<Vec<IpAddr>>>,
    calls: AtomicUsize,
}

impl Scripted {
    pub fn new(answers: Vec<Vec<&str>>) -> Arc<Self> {
        let parsed = answers
            .into_iter()
            .map(|ips| Ok(ips.into_iter().map(|ip| ip.parse().unwrap()).collect()));
        Arc::new(Self {
            answers: Mutex::new(parsed.collect()),
            last: Mutex::new(None),
            calls: AtomicUsize::new(0),
        })
    }

    /// Every lookup fails.
    pub fn failing() -> Arc<Self> {
        let s = Self::new(Vec::new());
        let err = io::Error::new(io::ErrorKind::NotFound, "no such host");
        s.answers.lock().unwrap().push_back(Err(err));
        s
    }

    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Resolver for Scripted {
    async fn resolve(&self, _host: &str, _port: u16) -> io::Result<Vec<IpAddr>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let next = self.answers.lock().unwrap().pop_front();
        match next {
            Some(Ok(ips)) => {
                *self.last.lock().unwrap() = Some(ips.clone());
                Ok(ips)
            }
            Some(Err(err)) => Err(err),
            None => (*self.last.lock().unwrap())
                .clone()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such host")),
        }
    }
}

/// A name server that never answers.
#[derive(Debug)]
pub struct Silent;

#[async_trait]
impl Resolver for Silent {
    async fn resolve(&self, _host: &str, _port: u16) -> io::Result<Vec<IpAddr>> {
        std::future::pending().await
    }
}

/// Strict settings trusting only the test CA.
pub fn settings() -> EgressSettings {
    EgressSettings {
        trust_only_pem: Some(server::CA.to_vec()),
        ..EgressSettings::default()
    }
}

/// A strict guard over `resolver`: loopback is blocked like every private address.
pub fn strict(resolver: Arc<Scripted>) -> EgressGuard {
    EgressGuard::new(settings())
        .unwrap()
        .with_resolver(resolver)
}

/// A strict guard that may reach the local test server at 127.0.0.1 and nothing else private.
pub fn reaching_loopback(resolver: Arc<Scripted>, settings: EgressSettings) -> EgressGuard {
    EgressGuard::new(settings)
        .unwrap()
        .with_resolver(resolver)
        .exempt_for_tests(LOOPBACK)
}

pub fn get(url: &str) -> EgressRequest {
    EgressRequest {
        allowlist: EgressAllowlist::any(),
        method: EgressMethod::Get,
        url: url.to_owned(),
        headers: Vec::new(),
        body: Bytes::new(),
    }
}
