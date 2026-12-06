//! A tenant's remote Pinning Service API (phase 6, decisions C5 and C9; the IPFS Pinning
//! Service API spec).
//!
//! The endpoint is tenant-chosen, so every request goes through the egress guard with the
//! tenant's allowlist (the adapter is in `crates/adapters/ipfs-kubo`, over `EgressClient`). An
//! egress refusal is 422 `egress_blocked`; an unreachable or failing service is `unavailable`.

use std::fmt;

use async_trait::async_trait;
use rustdrive_domain::{Cid, EgressAllowlist, RemotePinState};

use crate::error::AppError;

/// The service a request goes to. The token is the unsealed access token, held only for the
/// call.
#[derive(Clone)]
pub struct RemoteService<'a> {
    /// `https://` base URL of the Pinning Service API.
    pub endpoint: &'a str,
    pub token: &'a str,
    pub allowlist: &'a EgressAllowlist,
}

impl fmt::Debug for RemoteService<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteService")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

/// A pin request as the service reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemotePin {
    /// The service's `requestid`.
    pub request_id: String,
    pub status: RemotePinState,
}

#[async_trait]
pub trait RemotePinningPort: Send + Sync + fmt::Debug {
    /// `POST /pins` with `cid` and `name` (the pin record's ID, never a file name).
    async fn add_pin(
        &self,
        service: &RemoteService<'_>,
        cid: &Cid,
        name: &str,
    ) -> Result<RemotePin, AppError>;

    /// `GET /pins/{requestid}`.
    async fn pin_status(
        &self,
        service: &RemoteService<'_>,
        request_id: &str,
    ) -> Result<RemotePin, AppError>;

    /// `DELETE /pins/{requestid}`; a pin the service no longer knows succeeds.
    async fn remove_pin(
        &self,
        service: &RemoteService<'_>,
        request_id: &str,
    ) -> Result<(), AppError>;
}
