//! The `sites` role (phase 6, decisions C15 and C16): published folder snapshots served at
//! `<slug>.<sites.domain>`, a different registrable domain from the app. W2-SITES-ROLE
//! implements it (task 5.3); wave 1 is the skeleton, whose router answers 404 to every request.
//!
//! - [`host`]: `Host` → slug (anything but `<slug>.<sites.domain>` is 404, the apex a fixed
//!   page).
//! - [`headers`]: the response headers every answer carries: no `Set-Cookie` ever, the site's
//!   `Content-Security-Policy`, `X-Content-Type-Options: nosniff`, `Referrer-Policy:
//!   no-referrer`, `Cross-Origin-Resource-Policy: same-site`.
//! - [`serve`]: slug → site → current snapshot → path, cached for `sites.cache_seconds`;
//!   files decrypted and streamed through the download path's reader; `index.html` for
//!   directories, listings off by default, the SPA fallback, 410 for a shredded version.
//! - [`startup`]: the refusal to start when `sites.domain` shares a registrable domain with an
//!   app host (public suffix list).

pub mod headers;
pub mod host;
pub mod serve;
pub mod startup;

use axum::Router;
use axum::http::StatusCode;

/// The router of the `sites` role. Wave 1: every request is 404.
pub fn router() -> Router {
    Router::new().fallback(|| async { StatusCode::NOT_FOUND })
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, header};
    use tower::ServiceExt;

    use super::*;

    #[tokio::test]
    async fn the_wave_one_router_answers_404_without_cookies() {
        let request = Request::builder()
            .uri("/index.html")
            .header(header::HOST, "blog.sites.localhost")
            .body(Body::empty())
            .unwrap();
        let response = router().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(response.headers().get(header::SET_COOKIE).is_none());
    }
}
