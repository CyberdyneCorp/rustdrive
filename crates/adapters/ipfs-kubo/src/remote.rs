//! `RemotePinningPort` over the IPFS Pinning Service API, always through the egress guard
//! with the tenant's allowlist (decision C9b): the endpoint is tenant-chosen, so it gets the
//! phase-5 rules (HTTPS only, no private addresses, no redirects, no proxy, the response cap).
//!
//! Calls: `POST /pins` (`{cid, name}`), `GET /pins/{requestid}`, `DELETE /pins/{requestid}`,
//! each with `Authorization: Bearer <token>`. An egress refusal is 422 `egress_blocked`; an
//! unreachable service, 429 or a server error is `unavailable` (the job retries); 404 is
//! `not_found`; any other 4xx (a bad or revoked token, a rejected request) is `invalid`, which
//! retrying cannot fix, with the status in the source for the admin; a body that is not a
//! `PinStatus` is `internal`.

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use rustdrive_application::AppError;
use rustdrive_application::ports::egress_client::{
    EgressClient, EgressError, EgressMethod, EgressRequest, EgressResponse,
};
use rustdrive_application::ports::{RemotePin, RemotePinningPort, RemoteService};
use rustdrive_domain::{Cid, RemotePinState};
use serde::{Deserialize, Serialize};

use crate::multipart::encode_path;

/// The Pinning Service API client.
#[derive(Debug, Clone)]
pub struct RemotePinningClient {
    egress: Arc<dyn EgressClient>,
}

#[derive(Serialize)]
struct PinRequest<'a> {
    cid: &'a str,
    name: &'a str,
}

/// The API's `PinStatus`, the fields Rustdrive reads.
#[derive(Deserialize)]
struct PinStatus {
    requestid: String,
    status: String,
}

impl RemotePinningClient {
    pub fn new(egress: Arc<dyn EgressClient>) -> Self {
        Self { egress }
    }

    async fn call(
        &self,
        service: &RemoteService<'_>,
        method: EgressMethod,
        path: &str,
        body: Option<Vec<u8>>,
    ) -> Result<EgressResponse, AppError> {
        let mut headers = vec![
            (
                "Authorization".to_owned(),
                format!("Bearer {}", service.token),
            ),
            ("Accept".to_owned(), "application/json".to_owned()),
        ];
        if body.is_some() {
            headers.push(("Content-Type".to_owned(), "application/json".to_owned()));
        }
        let request = EgressRequest {
            allowlist: service.allowlist.clone(),
            method,
            url: format!("{}{path}", service.endpoint.trim_end_matches('/')),
            headers,
            body: body.map(Bytes::from).unwrap_or_default(),
        };
        self.egress.send(request).await.map_err(egress_error)
    }
}

fn egress_error(err: EgressError) -> AppError {
    match err {
        EgressError::Blocked(class) => AppError::egress_blocked(class),
        other => AppError::unavailable("the remote pinning service could not be reached")
            .with_source(other),
    }
}

fn refused(status: u16) -> AppError {
    let err = match status {
        404 => AppError::not_found(),
        429 => AppError::unavailable("the remote pinning service is rate limiting"),
        400..=499 => AppError::invalid(
            "the remote pinning service rejected the request (check its endpoint and token)",
        ),
        _ => AppError::unavailable("the remote pinning service refused the call"),
    };
    err.with_source(format!("status {status}"))
}

fn parse(response: &EgressResponse) -> Result<RemotePin, AppError> {
    if !(200..300).contains(&response.status) {
        return Err(refused(response.status));
    }
    let malformed = || AppError::internal("the remote pinning service sent no PinStatus");
    let status: PinStatus = serde_json::from_slice(&response.body).map_err(|_| malformed())?;
    let state = RemotePinState::parse(&status.status).ok_or_else(malformed)?;
    if status.requestid.is_empty() || status.requestid.len() > 256 {
        return Err(malformed());
    }
    Ok(RemotePin {
        request_id: status.requestid,
        status: state,
    })
}

fn pin_path(request_id: &str) -> String {
    format!("/pins/{}", encode_path(request_id).replace('/', "%2F"))
}

#[async_trait]
impl RemotePinningPort for RemotePinningClient {
    async fn add_pin(
        &self,
        service: &RemoteService<'_>,
        cid: &Cid,
        name: &str,
    ) -> Result<RemotePin, AppError> {
        let body = serde_json::to_vec(&PinRequest {
            cid: cid.as_str(),
            name,
        })
        .map_err(AppError::internal)?;
        let response = self
            .call(service, EgressMethod::Post, "/pins", Some(body))
            .await?;
        parse(&response)
    }

    async fn pin_status(
        &self,
        service: &RemoteService<'_>,
        request_id: &str,
    ) -> Result<RemotePin, AppError> {
        let path = pin_path(request_id);
        let response = self.call(service, EgressMethod::Get, &path, None).await?;
        parse(&response)
    }

    async fn remove_pin(
        &self,
        service: &RemoteService<'_>,
        request_id: &str,
    ) -> Result<(), AppError> {
        let path = pin_path(request_id);
        let response = self
            .call(service, EgressMethod::Delete, &path, None)
            .await?;
        match response.status {
            200..=299 | 404 => Ok(()),
            status => Err(refused(status)),
        }
    }
}
