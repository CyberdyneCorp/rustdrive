//! `X-Rustdrive-Consistency` (phase 7, decision S7; phase 8, decision T10;
//! docs/api/conventions.md): read-your-writes when listings and metadata reads may come from a
//! read replica.
//!
//! The api role mounts [`layer`] only when `database.replica_url` is set; without a replica no
//! token is sent and every read goes to the primary, as before.
//!
//! A token is `e{epoch}:{lsn}`: the primary's WAL position on the shard of the tenant's
//! placement `epoch` ([`ConsistencyToken`]). A phase-7 token, a bare WAL position, is epoch 1.
//!
//! - A response whose request committed a transaction carries the primary's WAL position after
//!   the commit, whatever the method or status. So does a change-feed page
//!   ([`consistency::note_primary_read`]): a client that reloads a listing because of a change
//!   must not read a replica that has not replayed it. The change stream cannot add headers once
//!   open, so it sends the token as a `: consistency <token>` comment before each batch
//!   ([`comment`]), read from the [`Positions`] extension this layer adds to every request.
//! - The epoch is the placement the router found for the request's tenant
//!   ([`tenancy::consistency::note_placement`]); epoch 1 when the request named no tenant. The
//!   position is read on the shard of that placement ([`ShardPositions`]): a position from
//!   another shard's database, under the right epoch, would be trusted on this shard's replica.
//!   A request routed to a shard with no position source, or routed nowhere on a node with
//!   several, gets no token rather than another database's.
//! - Idempotent writes (`Idempotency-Key`) run their handler on a spawned task, outside the
//!   scope, so the handler's own commit is not seen here. The key's claim commits inside the
//!   scope first, and the position is read after the handler has finished, so the response
//!   still carries a token at or past the handler's commit.
//! - A `GET` or `HEAD` with a token reads a replica that has replayed it, or the primary once
//!   `database.replica_max_wait_ms` has passed. Without a token it reads the replica as it is.
//!   A malformed token, or one whose epoch is not the tenant's current placement (the tenant
//!   moved since), reads the primary.
//! - Any other method reads the primary.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method};
use axum::middleware::{self, Next};
use axum::response::Response;
use rustdrive_application::consistency;
use rustdrive_application::ports::WalPositions;
use rustdrive_application::tenancy;
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::tenancy::consistency::{ConsistencyToken, Placement};
use rustdrive_application::{AppError, ReadConsistency};
use rustdrive_domain::shard::{PlacementEpoch, ShardId};

/// The request and response header.
pub const HEADER: &str = rustdrive_api_types::headers::CONSISTENCY;

/// Each served shard's primary WAL positions: a token's position comes from the database of
/// the tenant's shard.
#[derive(Debug, Clone)]
pub struct ShardPositions(Arc<BTreeMap<ShardId, Arc<dyn WalPositions>>>);

impl ShardPositions {
    /// `positions` for the only shard `router` serves. `None` when it serves several: one
    /// database's positions would be stamped on another shard's tokens, so the layer is not
    /// mounted and every read goes to the primary until each shard has its own source.
    pub fn sole(router: &TenantRouter, positions: Arc<dyn WalPositions>) -> Option<Self> {
        let mut shards = router.shards();
        let (Some(shard), None) = (shards.next(), shards.next()) else {
            tracing::warn!("no consistency tokens: several shards share one WAL position source");
            return None;
        };
        Some(Self::new([(shard.id().clone(), positions)]))
    }

    pub fn new(shards: impl IntoIterator<Item = (ShardId, Arc<dyn WalPositions>)>) -> Self {
        Self(Arc::new(shards.into_iter().collect()))
    }

    /// The positions of `shard`; with no shard (a request routed to no tenant), those of the
    /// only shard, if there is one.
    fn of(&self, shard: Option<&ShardId>) -> Option<&Arc<dyn WalPositions>> {
        match shard {
            Some(shard) => self.0.get(shard),
            None if self.0.len() == 1 => self.0.values().next(),
            None => None,
        }
    }
}

/// The primary's WAL positions and the request's placement, as a request extension where the
/// layer is mounted (a node with a replica). Handlers that stream use it to send tokens after
/// the headers have gone out.
#[derive(Debug, Clone)]
pub struct Positions {
    shards: ShardPositions,
    placement: Placement,
}

impl Positions {
    /// The token for the current position of the primary of the request's shard, on the
    /// request's placement. An error when that shard has no position source here.
    pub async fn token(&self) -> Result<ConsistencyToken, AppError> {
        let shard = self.placement.shard();
        let positions = self
            .shards
            .of(shard.as_ref())
            .ok_or_else(|| AppError::internal(format!("no WAL positions for shard {shard:?}")))?;
        let position = positions.current().await?;
        Ok(self.placement.token(position))
    }
}

/// Runs every request at its read consistency and stamps the token on responses that wrote or
/// showed primary state. Without `positions` (no replica) the router is returned unchanged.
pub fn layer(router: Router, positions: Option<ShardPositions>) -> Router {
    match positions {
        Some(positions) => router.layer(middleware::from_fn_with_state(positions, stamp_and_scope)),
        None => router,
    }
}

async fn stamp_and_scope(
    State(shards): State<ShardPositions>,
    mut request: Request,
    next: Next,
) -> Response {
    let (read, sent) = read_consistency(request.method(), request.headers());
    let positions = Positions {
        shards,
        placement: Placement::default(),
    };
    request.extensions_mut().insert(positions.clone());
    let placed = tenancy::consistency::scope(sent, positions.placement.clone(), next.run(request));
    let (mut response, outcome) = consistency::scope(read, placed).await;
    if outcome.needs_token() {
        stamp(&positions, &mut response).await;
    }
    response
}

/// The change stream's token comment, without its leading `:`: `consistency e1:16/B374D848`.
pub fn comment(token: ConsistencyToken) -> String {
    format!("consistency {token}")
}

/// The consistency a request's reads may use, and the placement epoch of the token it sent,
/// which the router checks against the tenant's once the request is routed.
pub fn read_consistency(
    method: &Method,
    headers: &HeaderMap,
) -> (ReadConsistency, Option<PlacementEpoch>) {
    if method != Method::GET && method != Method::HEAD {
        return (ReadConsistency::Primary, None);
    }
    let Some(token) = headers.get(HEADER) else {
        return (ReadConsistency::Eventual, None);
    };
    token
        .to_str()
        .ok()
        .and_then(|t| t.trim().parse::<ConsistencyToken>().ok())
        .map_or((ReadConsistency::Primary, None), |t| {
            (ReadConsistency::AtLeast(t.position), Some(t.epoch))
        })
}

/// Adds the primary's current position. Without it the client's next read may be stale, but
/// the write succeeded, so a failure is logged and the response goes out unchanged.
async fn stamp(positions: &Positions, response: &mut Response) {
    match positions.token().await {
        Ok(token) => {
            // A token is 'e', digits, ':', hex and '/': always a valid header value.
            if let Ok(value) = HeaderValue::from_str(&token.to_string()) {
                response.headers_mut().insert(HEADER, value);
            }
        }
        Err(err) => tracing::warn!(error = %err, "no consistency token for a response"),
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_application::WalPosition;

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
        let first = Some(PlacementEpoch::FIRST);
        for method in [Method::GET, Method::HEAD] {
            let read = |token| read_consistency(&method, &headers(token));
            assert_eq!(read(Some("16/B374D848")), (at, first));
            assert_eq!(read(Some("e1:16/B374D848")), (at, first));
            assert_eq!(read(Some("e2:16/B374D848")), (at, Some(PlacementEpoch(2))));
            assert_eq!(read(None), (ReadConsistency::Eventual, None));
        }
    }

    #[test]
    fn other_methods_and_malformed_tokens_read_the_primary() {
        let primary = (ReadConsistency::Primary, None);
        for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
            assert_eq!(read_consistency(&method, &headers(Some("e1:0/1"))), primary);
            assert_eq!(read_consistency(&method, &headers(None)), primary);
        }
        for token in ["", "16", "x/1", "123456789/0", "e0:0/1", "e1:", "1:0/1"] {
            assert_eq!(
                read_consistency(&Method::GET, &headers(Some(token))),
                primary,
                "{token:?}"
            );
        }
    }
}
