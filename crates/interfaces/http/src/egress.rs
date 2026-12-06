//! The egress guard the webhook routes check targets with (decisions C5 and C8 of phase 5).
//!
//! The api role installs its `EgressClient` with [`layer`]; the webhook handlers read it as a
//! request extension. It is not part of [`crate::AppState`], so the router tests that never
//! create a subscription need not build one. Without the layer every check is undecided
//! ([`NoEgress`]), so creating a subscription or changing its target answers 503 `unavailable`
//! (after the usual 403 and 404 answers): a target is never accepted unchecked.

use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::{Extension, Router};
use rustdrive_application::ports::EgressClient;
use rustdrive_application::usecases::webhooks::manage::NoEgress;

/// Makes `client` available to the webhook handlers.
pub fn layer(router: Router, client: Arc<dyn EgressClient>) -> Router {
    router.layer(Extension(Egress(client)))
}

/// The installed egress client, or [`NoEgress`] when none is installed.
#[derive(Clone)]
pub(crate) struct Egress(pub(crate) Arc<dyn EgressClient>);

impl<S: Send + Sync> FromRequestParts<S> for Egress {
    type Rejection = Infallible;

    fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        let installed = parts.extensions.get::<Self>().cloned();
        std::future::ready(Ok(installed.unwrap_or_else(|| Self(Arc::new(NoEgress)))))
    }
}
