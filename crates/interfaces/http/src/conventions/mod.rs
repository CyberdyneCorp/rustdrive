//! API conventions shared by every `/v1` route (spec `api-conventions`):
//!
//! - [`page_token`]: HMAC-signed page tokens bound to tenant and query; tampered tokens answer
//!   400, expired ones 410 `cursor_expired`.
//! - [`fields`]: `fields=` partial responses over typed DTOs.
//! - [`etag`]: entity tags, `If-None-Match` (304) and `If-Match` (412 `precondition_failed`).
//! - [`idempotency`]: `Idempotency-Key` replay of JSON create responses (decision A14).
//!
//! Problem+json errors live in `crate::error`. [`apply`] installs the middleware and the page
//! token signer on the `/v1` router.

pub mod etag;
pub mod fields;
pub mod idempotency;
pub mod page_token;

use axum::{Extension, Router};

pub use etag::{EntityTag, IfMatch, Tagged};
pub use fields::Fields;
pub use page_token::{MAX_CURSOR_LEN, PageTokens, QueryBinding};

use crate::state::AppState;

/// Installs the conventions' middleware and `page_tokens` on `router`.
pub(crate) fn apply(
    router: Router<AppState>,
    app: &AppState,
    page_tokens: PageTokens,
) -> Router<AppState> {
    router
        .layer(axum::middleware::from_fn_with_state(
            app.clone(),
            idempotency::middleware,
        ))
        .layer(axum::middleware::from_fn(etag::middleware))
        .layer(Extension(page_tokens))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test code")]
mod tests;
