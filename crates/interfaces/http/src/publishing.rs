//! The publishing ports the phase-6 routes use (decision C22): IPFS, the remote pinning client,
//! Arweave and the confirmation lifetime.
//!
//! The api role installs its [`Publishing`] with [`layer`]; the handlers read it as a request
//! extension, like the egress client ([`crate::egress`]). It is not part of
//! [`crate::AppState`], so no existing router or test changes. Without the layer every port is
//! off: the routes that need one answer 503 `unavailable` after the usual 401, 403 and 404
//! answers.

use std::convert::Infallible;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::{Extension, Router};
use rustdrive_application::publishing::Publishing;

/// Makes `publishing` available to the phase-6 handlers.
pub fn layer(router: Router, publishing: Publishing) -> Router {
    router.layer(Extension(PublishingPorts(publishing)))
}

/// The installed publishing ports, or every port off when none are installed.
#[derive(Debug, Clone)]
#[allow(dead_code, reason = "the wave-2 handlers read the ports")]
pub(crate) struct PublishingPorts(pub(crate) Publishing);

impl<S: Send + Sync> FromRequestParts<S> for PublishingPorts {
    type Rejection = Infallible;

    fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        let installed = parts.extensions.get::<Self>().cloned();
        std::future::ready(Ok(installed.unwrap_or_else(|| Self(Publishing::off()))))
    }
}
