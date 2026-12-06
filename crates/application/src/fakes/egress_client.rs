use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

use async_trait::async_trait;
use bytes::Bytes;
use rustdrive_domain::{BlockClass, EgressAllowlist};

use crate::ports::EgressClient;
use crate::ports::egress_client::{EgressError, EgressRequest, EgressResponse};

/// Scripted egress: the allowlist and blocked hosts are applied like the adapter's checks
/// before DNS, then each request takes the next scripted outcome, else `200` with an empty
/// body. Records every request that passed the checks.
#[derive(Debug, Default)]
pub struct FakeEgress {
    script: Mutex<VecDeque<Result<EgressResponse, EgressError>>>,
    blocked: Mutex<BTreeMap<String, BlockClass>>,
    sent: Mutex<Vec<EgressRequest>>,
}

impl FakeEgress {
    /// The next request that passes the checks answers `outcome`.
    pub fn respond(&self, outcome: Result<EgressResponse, EgressError>) {
        lock(&self.script).push_back(outcome);
    }

    /// The next request answers `status` with an empty body.
    pub fn respond_status(&self, status: u16) {
        self.respond(Ok(response(status)));
    }

    /// Requests to `host` (and `check_target` of it) are refused with `class`, as private or
    /// unresolvable addresses would be.
    pub fn block_host(&self, host: &str, class: BlockClass) {
        lock(&self.blocked).insert(host.to_ascii_lowercase(), class);
    }

    /// Every request that passed the checks, in order.
    pub fn requests(&self) -> Vec<EgressRequest> {
        lock(&self.sent).clone()
    }

    fn check(&self, url: &str, allowlist: &EgressAllowlist) -> Result<(), EgressError> {
        let host = host_of(url).ok_or(EgressError::Blocked(BlockClass::Url))?;
        if !url
            .get(..8)
            .is_some_and(|s| s.eq_ignore_ascii_case("https://"))
        {
            return Err(EgressError::Blocked(BlockClass::Scheme));
        }
        if !allowlist.allows(&host) {
            return Err(EgressError::Blocked(BlockClass::NotAllowlisted));
        }
        match lock(&self.blocked).get(&host) {
            Some(class) => Err(EgressError::Blocked(*class)),
            None => Ok(()),
        }
    }
}

/// An answer with `status` and no body.
pub fn response(status: u16) -> EgressResponse {
    EgressResponse {
        status,
        headers: Vec::new(),
        body: Bytes::new(),
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The lower-case host of an `http(s)://host[:port]/...` URL.
fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?']).next()?;
    let host = authority.rsplit_once(':').map_or(authority, |(h, _)| h);
    (!host.is_empty() && !authority.contains('@')).then(|| host.to_ascii_lowercase())
}

#[async_trait]
impl EgressClient for FakeEgress {
    async fn send(&self, request: EgressRequest) -> Result<EgressResponse, EgressError> {
        self.check(&request.url, &request.allowlist)?;
        lock(&self.sent).push(request);
        lock(&self.script)
            .pop_front()
            .unwrap_or_else(|| Ok(response(200)))
    }

    async fn check_target(
        &self,
        url: &str,
        allowlist: &EgressAllowlist,
    ) -> Result<(), EgressError> {
        self.check(url, allowlist)
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::HostPattern;

    use super::*;
    use crate::ports::egress_client::EgressMethod;

    fn post(url: &str, allowlist: EgressAllowlist) -> EgressRequest {
        EgressRequest {
            allowlist,
            method: EgressMethod::Post,
            url: url.into(),
            headers: Vec::new(),
            body: Bytes::from_static(b"{}"),
        }
    }

    #[tokio::test]
    async fn scripted_answers_come_in_order_then_200() {
        let egress = FakeEgress::default();
        egress.respond_status(503);
        egress.respond(Err(EgressError::Timeout));
        let url = "https://hooks.example.com/rd";
        let first = egress.send(post(url, EgressAllowlist::any())).await;
        assert_eq!(first.unwrap().status, 503);
        let second = egress.send(post(url, EgressAllowlist::any())).await;
        assert_eq!(second.unwrap_err(), EgressError::Timeout);
        let third = egress.send(post(url, EgressAllowlist::any())).await;
        assert_eq!(third.unwrap().status, 200);
        assert_eq!(egress.requests().len(), 3);
    }

    #[tokio::test]
    async fn checks_run_before_anything_is_sent() {
        let egress = FakeEgress::default();
        egress.block_host("internal.example.com", BlockClass::PrivateAddress);
        let only = EgressAllowlist::only(vec![HostPattern::parse("*.example.com").unwrap()]);
        let only = only.unwrap();
        let cases = [
            ("http://hooks.example.com/", BlockClass::Scheme),
            ("https://hooks.example.org/", BlockClass::NotAllowlisted),
            ("https://internal.example.com/", BlockClass::PrivateAddress),
            ("https://user@hooks.example.com/", BlockClass::Url),
        ];
        for (url, class) in cases {
            let err = egress.send(post(url, only.clone())).await.unwrap_err();
            assert_eq!(err, EgressError::Blocked(class), "{url}");
            let err = egress.check_target(url, &only).await.unwrap_err();
            assert_eq!(err, EgressError::Blocked(class), "{url}");
        }
        assert_eq!(egress.requests().len(), 0);
        let ok = egress.check_target("https://hooks.example.com:8443/x", &only);
        assert!(ok.await.is_ok());
    }
}
