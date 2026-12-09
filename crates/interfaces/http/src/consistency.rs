//! `X-Rustdrive-Consistency` (phase 7, decision S7; docs/api/conventions.md): read-your-writes
//! when listings and metadata reads may come from a read replica.
//!
//! The api role mounts [`layer`] only when `database.replica_url` is set; without a replica no
//! token is sent and every read goes to the primary, as before.
//!
//! - A response whose request committed a transaction carries the primary's WAL position after
//!   the commit, whatever the method or status. So does a change-feed page
//!   ([`consistency::note_primary_read`]): a client that reloads a listing because of a change
//!   must not read a replica that has not replayed it. The change stream cannot add headers once
//!   open, so it sends the token as a `: consistency <position>` comment before each batch
//!   ([`comment`]), read from the [`Positions`] extension this layer adds to every request.
//! - Idempotent writes (`Idempotency-Key`) run their handler on a spawned task, outside the
//!   scope, so the handler's own commit is not seen here. The key's claim commits inside the
//!   scope first, and the position is read after the handler has finished, so the response
//!   still carries a token at or past the handler's commit.
//! - A `GET` or `HEAD` with a token reads a replica that has replayed it, or the primary once
//!   `database.replica_max_wait_ms` has passed. Without a token it reads the replica as it is.
//!   A malformed token reads the primary.
//! - Any other method reads the primary.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method};
use axum::middleware::{self, Next};
use axum::response::Response;
use rustdrive_application::consistency;
use rustdrive_application::ports::WalPositions;
use rustdrive_application::{ReadConsistency, WalPosition};

/// The request and response header.
pub const HEADER: &str = rustdrive_api_types::headers::CONSISTENCY;

/// The primary's WAL positions, as a request extension where the layer is mounted (a node with
/// a replica). Handlers that stream use it to send tokens after the headers have gone out.
#[derive(Debug, Clone)]
pub struct Positions(pub Arc<dyn WalPositions>);

/// Runs every request at its read consistency and stamps the token on responses that wrote or
/// showed primary state. Without `positions` (no replica) the router is returned unchanged.
pub fn layer(router: Router, positions: Option<Arc<dyn WalPositions>>) -> Router {
    match positions {
        Some(positions) => router.layer(middleware::from_fn_with_state(positions, stamp_and_scope)),
        None => router,
    }
}

async fn stamp_and_scope(
    State(positions): State<Arc<dyn WalPositions>>,
    mut request: Request,
    next: Next,
) -> Response {
    let read = read_consistency(request.method(), request.headers());
    request
        .extensions_mut()
        .insert(Positions(Arc::clone(&positions)));
    let (mut response, outcome) = consistency::scope(read, next.run(request)).await;
    if outcome.needs_token() {
        stamp(positions.as_ref(), &mut response).await;
    }
    response
}

/// The change stream's token comment, without its leading `:`: `consistency 16/B374D848`.
pub fn comment(position: WalPosition) -> String {
    format!("consistency {position}")
}

/// The consistency a request's reads may use.
pub fn read_consistency(method: &Method, headers: &HeaderMap) -> ReadConsistency {
    if method != Method::GET && method != Method::HEAD {
        return ReadConsistency::Primary;
    }
    let Some(token) = headers.get(HEADER) else {
        return ReadConsistency::Eventual;
    };
    token
        .to_str()
        .ok()
        .and_then(|t| t.trim().parse::<WalPosition>().ok())
        .map_or(ReadConsistency::Primary, ReadConsistency::AtLeast)
}

/// Adds the primary's current position. Without it the client's next read may be stale, but
/// the write succeeded, so a failure is logged and the response goes out unchanged.
async fn stamp(positions: &dyn WalPositions, response: &mut Response) {
    match positions.current().await {
        Ok(position) => {
            // A WAL position is ASCII hex and '/', always a valid header value.
            if let Ok(value) = HeaderValue::from_str(&position.to_string()) {
                response.headers_mut().insert(HEADER, value);
            }
        }
        Err(err) => tracing::warn!(error = %err, "no consistency token for a response"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(token: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(token) = token {
            headers.insert(HEADER, HeaderValue::from_str(token).unwrap());
        }
        headers
    }

    #[test]
    fn reads_with_a_token_wait_for_it_and_reads_without_one_are_eventual() {
        let at = ReadConsistency::AtLeast(WalPosition::new(0x16_B374_D848));
        for method in [Method::GET, Method::HEAD] {
            assert_eq!(read_consistency(&method, &headers(Some("16/B374D848"))), at);
            assert_eq!(
                read_consistency(&method, &headers(None)),
                ReadConsistency::Eventual
            );
        }
    }

    #[test]
    fn other_methods_and_malformed_tokens_read_the_primary() {
        for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
            assert_eq!(
                read_consistency(&method, &headers(Some("0/1"))),
                ReadConsistency::Primary
            );
            assert_eq!(
                read_consistency(&method, &headers(None)),
                ReadConsistency::Primary
            );
        }
        for token in ["", "16", "x/1", "123456789/0"] {
            assert_eq!(
                read_consistency(&Method::GET, &headers(Some(token))),
                ReadConsistency::Primary,
                "{token:?}"
            );
        }
    }
}
