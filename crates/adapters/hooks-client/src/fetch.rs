//! `HttpFetch` requests sent through the egress guard (`EgressClient`) with the tenant's
//! allowlist; a refusal returns only its class to the component, never an address.
//!
//! The guard's own limits apply (HTTPS only, public addresses, no redirects, its timeout and
//! body cap). An answer must also fit one protocol frame: a body and headers above
//! [`MAX_CHUNK_BYTES`] are refused as `too_large`.

use rustdrive_application::ports::{EgressClient, EgressMethod, EgressRequest};
use rustdrive_domain::EgressAllowlist;
use rustdrive_hooks_protocol::{FetchRequest, FetchResult, MAX_CHUNK_BYTES};

/// Sends `request` for a run of a tenant with `allowlist`.
pub async fn serve(
    egress: &dyn EgressClient,
    allowlist: &EgressAllowlist,
    request: FetchRequest,
) -> FetchResult {
    let Some(method) = EgressMethod::parse(&request.method) else {
        return error("method_not_allowed");
    };
    let sent = egress
        .send(EgressRequest {
            allowlist: allowlist.clone(),
            method,
            url: request.url,
            headers: request.headers,
            body: request.body,
        })
        .await;
    match sent {
        Ok(response) if fits(&response.headers, response.body.len()) => FetchResult::Response {
            status: response.status,
            headers: response.headers,
            body: response.body,
        },
        Ok(_) => error("too_large"),
        Err(err) => error(err.class()),
    }
}

fn error(class: &str) -> FetchResult {
    FetchResult::Error {
        class: class.to_owned(),
    }
}

/// Whether an answer fits one frame once base64-encoded.
fn fits(headers: &[(String, String)], body: usize) -> bool {
    let headers: usize = headers.iter().map(|(k, v)| k.len() + v.len()).sum();
    headers.saturating_add(body) <= MAX_CHUNK_BYTES
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use rustdrive_application::fakes::FakeEgress;
    use rustdrive_application::ports::{EgressError, EgressResponse};
    use rustdrive_domain::{BlockClass, HostPattern};

    use super::*;

    fn get(url: &str) -> FetchRequest {
        FetchRequest {
            method: "get".into(),
            url: url.into(),
            headers: vec![("accept".into(), "application/json".into())],
            body: Bytes::new(),
        }
    }

    #[tokio::test]
    async fn a_fetch_goes_through_the_guard_with_the_tenant_allowlist() {
        let egress = FakeEgress::default();
        egress.respond(Ok(EgressResponse {
            status: 200,
            headers: vec![("content-type".into(), "text/plain".into())],
            body: Bytes::from_static(b"ok"),
        }));
        let allowlist =
            EgressAllowlist::only(vec![HostPattern::parse("api.example.com").unwrap()]).unwrap();

        let result = serve(&egress, &allowlist, get("https://api.example.com/x")).await;

        assert_eq!(
            result,
            FetchResult::Response {
                status: 200,
                headers: vec![("content-type".into(), "text/plain".into())],
                body: Bytes::from_static(b"ok"),
            }
        );
        let sent = egress.requests();
        assert_eq!(sent[0].method, EgressMethod::Get);
        assert_eq!(sent[0].allowlist, allowlist);
    }

    #[tokio::test]
    async fn refusals_name_only_their_class() {
        let egress = FakeEgress::default();
        egress.block_host("169.254.169.254", BlockClass::PrivateAddress);
        let any = EgressAllowlist::any();

        let metadata_ip = serve(&egress, &any, get("https://169.254.169.254/latest")).await;
        assert_eq!(metadata_ip, error("private_address"));
        let plain_http = serve(&egress, &any, get("http://169.254.169.254/latest")).await;
        assert_eq!(plain_http, error("scheme"));
        let outside = EgressAllowlist::only(Vec::new()).unwrap();
        let blocked = serve(&egress, &outside, get("https://example.com/")).await;
        assert_eq!(blocked, error("not_allowlisted"));
        assert!(egress.requests().is_empty(), "nothing was sent");

        egress.respond(Err(EgressError::Timeout));
        assert_eq!(
            serve(&egress, &any, get("https://example.com/")).await,
            error("timeout")
        );
        let trace = FetchRequest {
            method: "TRACE".into(),
            ..get("https://example.com/")
        };
        assert_eq!(
            serve(&egress, &any, trace).await,
            error("method_not_allowed")
        );
    }

    #[tokio::test]
    async fn an_answer_larger_than_a_frame_is_refused() {
        let egress = FakeEgress::default();
        egress.respond(Ok(EgressResponse {
            status: 200,
            headers: Vec::new(),
            body: Bytes::from(vec![0; MAX_CHUNK_BYTES + 1]),
        }));
        let result = serve(
            &egress,
            &EgressAllowlist::any(),
            get("https://example.com/"),
        )
        .await;
        assert_eq!(result, error("too_large"));
    }
}
