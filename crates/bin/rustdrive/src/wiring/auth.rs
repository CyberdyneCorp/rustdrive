//! Request authentication: Pyloros token verification (`AuthPort`) plus tenant resolution.
//! Placeholder until the auth-pyloros adapter and the tenancy use case land (W2-AUTH,
//! W2-TENANCY): requests without a token get 401, requests with one get 503.

use std::sync::Arc;

use async_trait::async_trait;
use rustdrive_application::auth::{AuthRequest, RequestAuthenticator};
use rustdrive_application::{AppError, ErrorCode, RequestContext};

use super::not_wired;
use crate::config::Config;

pub fn authenticator(_config: &Config) -> Arc<dyn RequestAuthenticator> {
    Arc::new(PendingAuthenticator)
}

#[derive(Debug)]
struct PendingAuthenticator;

#[async_trait]
impl RequestAuthenticator for PendingAuthenticator {
    async fn authenticate(&self, request: &AuthRequest) -> Result<RequestContext, AppError> {
        if request.bearer.is_none() {
            return Err(AppError::new(
                ErrorCode::Unauthenticated,
                "a bearer token is required",
            ));
        }
        Err(not_wired("token verification"))
    }
}
