//! The placement epoch in the consistency token (phase 8, decision T10; docs/api/conventions.md,
//! "Consistency tokens").
//!
//! A WAL position means something on one database only, and a moved tenant's reads run on
//! another shard. So the `X-Rustdrive-Consistency` token names the tenant's placement too:
//! `e{epoch}:{lsn}` (`e2:16/B374D848`). A phase-7 token (a bare `16/B374D848`) is epoch 1, the
//! epoch every tenant starts at, so it keeps working for a tenant that never moved; the phase-7
//! form is still accepted for one release.
//!
//! The API's consistency layer parses the token before the request is authenticated, when the
//! tenant is not known yet, and runs the request inside [`scope`] with the token's epoch. The
//! router notes the tenant's placement, shard and epoch, when it hands out the tenant's services
//! ([`note_placement`]): a token from another placement is for another database, so the
//! request's reads go to the primary, the first counted as one the replica could not serve. The
//! response token carries the epoch noted, and its position is read on the shard noted
//! ([`Placement`]), when the token is stamped (for the change stream, after the headers went
//! out).

use std::fmt;
use std::future::Future;
use std::str::FromStr;
use std::sync::{Arc, Mutex, PoisonError};

use rustdrive_domain::shard::{PlacementEpoch, ShardId};

use crate::uow::{InvalidWalPosition, WalPosition};

/// An `X-Rustdrive-Consistency` token: a WAL position on the shard of the tenant's placement
/// `epoch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ConsistencyToken {
    pub epoch: PlacementEpoch,
    pub position: WalPosition,
}

impl fmt::Display for ConsistencyToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "e{}:{}", self.epoch.0, self.position)
    }
}

/// A consistency token that is neither `e{epoch}:{lsn}` nor a bare WAL position.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a consistency token is `e{{epoch}}:{{lsn}}` or a WAL position")]
pub struct InvalidConsistencyToken;

impl From<InvalidWalPosition> for InvalidConsistencyToken {
    fn from(_: InvalidWalPosition) -> Self {
        Self
    }
}

/// Most digits of an epoch, as many as `i64::MAX` has; a larger number fails to parse.
const MAX_EPOCH_DIGITS: usize = 19;

impl FromStr for ConsistencyToken {
    type Err = InvalidConsistencyToken;

    /// `e{epoch}:{lsn}`, the epoch a positive decimal number; or a bare `{lsn}`, epoch 1.
    fn from_str(token: &str) -> Result<Self, Self::Err> {
        let Some((epoch, position)) = token.split_once(':') else {
            return Ok(Self {
                epoch: PlacementEpoch::FIRST,
                position: token.parse()?,
            });
        };
        Ok(Self {
            epoch: parse_epoch(epoch)?,
            position: position.parse()?,
        })
    }
}

/// `e` and 1 to [`MAX_EPOCH_DIGITS`] decimal digits without a leading zero, at least 1.
fn parse_epoch(text: &str) -> Result<PlacementEpoch, InvalidConsistencyToken> {
    let digits = text.strip_prefix('e').ok_or(InvalidConsistencyToken)?;
    let decimal = (1..=MAX_EPOCH_DIGITS).contains(&digits.len())
        && !digits.starts_with('0')
        && digits.bytes().all(|b| b.is_ascii_digit());
    match digits.parse::<i64>() {
        Ok(epoch) if decimal && epoch >= PlacementEpoch::FIRST.0 => Ok(PlacementEpoch(epoch)),
        _ => Err(InvalidConsistencyToken),
    }
}

/// The placement (shard and epoch) of the tenant a request was routed to, shared by the
/// request's [`scope`] and whatever stamps its tokens later (the change stream). Before any
/// routing, and for a request that names no tenant, no shard is noted and the epoch is 1.
#[derive(Debug, Clone, Default)]
pub struct Placement(Arc<Mutex<Option<(ShardId, PlacementEpoch)>>>);

impl Placement {
    /// The epoch noted, or [`PlacementEpoch::FIRST`] when none was.
    pub fn epoch(&self) -> PlacementEpoch {
        self.noted()
            .map_or(PlacementEpoch::FIRST, |(_, epoch)| epoch)
    }

    /// The shard noted: the database the response token's position must come from. `None`
    /// before any routing.
    pub fn shard(&self) -> Option<ShardId> {
        self.noted().map(|(shard, _)| shard)
    }

    /// The token for `position` on this placement.
    pub fn token(&self, position: WalPosition) -> ConsistencyToken {
        ConsistencyToken {
            epoch: self.epoch(),
            position,
        }
    }

    fn noted(&self) -> Option<(ShardId, PlacementEpoch)> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn note(&self, shard: &ShardId, epoch: PlacementEpoch) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some((shard.clone(), epoch));
    }
}

struct TokenScope {
    /// The epoch of the token the request sent, if it sent a well-formed one.
    sent: Option<PlacementEpoch>,
    placement: Placement,
}

tokio::task_local! {
    static TOKEN: TokenScope;
}

/// Runs `request` knowing the epoch of the token it `sent`; [`note_placement`] records the
/// tenant's epoch in `placement`. Work `request` spawns onto other tasks is outside the scope.
pub async fn scope<F: Future>(
    sent: Option<PlacementEpoch>,
    placement: Placement,
    request: F,
) -> F::Output {
    TOKEN.scope(TokenScope { sent, placement }, request).await
}

/// Records that the current request runs for a tenant placed on `shard` at `epoch` (the router
/// calls it). When the request's token is from another placement, its position is for another
/// database: the replica is refused, so the request's reads go to the primary
/// ([`crate::consistency::note_replica_refused`]). A no-op outside a [`scope`].
pub fn note_placement(shard: &ShardId, epoch: PlacementEpoch) {
    let _ = TOKEN.try_with(|s| {
        s.placement.note(shard, epoch);
        if s.sent.is_some_and(|sent| sent != epoch) {
            crate::consistency::note_replica_refused();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consistency;
    use crate::uow::ReadConsistency;

    fn token(epoch: i64, position: u64) -> ConsistencyToken {
        ConsistencyToken {
            epoch: PlacementEpoch(epoch),
            position: WalPosition::new(position),
        }
    }

    #[test]
    fn the_epoch_form_round_trips() {
        let parsed: ConsistencyToken = "e2:16/B374D848".parse().unwrap();
        assert_eq!(parsed, token(2, 0x16_B374_D848));
        assert_eq!(parsed.to_string(), "e2:16/B374D848");
        let max = token(i64::MAX, u64::MAX);
        assert_eq!(max.to_string().parse::<ConsistencyToken>().unwrap(), max);
    }

    #[test]
    fn a_phase_7_token_is_epoch_1() {
        let parsed: ConsistencyToken = "16/B374D848".parse().unwrap();
        assert_eq!(parsed, token(1, 0x16_B374_D848));
        assert_eq!(parsed.to_string(), "e1:16/B374D848");
    }

    #[test]
    fn malformed_tokens_are_refused() {
        let bad = [
            "",
            "e2",
            "e2:",
            ":16/1",
            "2:16/1",
            "E2:16/1",
            "e0:16/1",
            "e-1:16/1",
            "e+1:16/1",
            "e01:16/1",
            "e1.5:16/1",
            "e9999999999999999999:16/1",
            "e1:e1:16/1",
            "e1:16",
            "e1:x/1",
            "16",
        ];
        for text in bad {
            assert_eq!(
                text.parse::<ConsistencyToken>(),
                Err(InvalidConsistencyToken),
                "{text:?}"
            );
        }
    }

    fn s1() -> ShardId {
        ShardId::parse("s1").unwrap()
    }

    /// Runs `body` as a request that sent a token of epoch `sent`, as the API layer does; returns
    /// the epoch noted, the consistency of the request's reads afterwards, and whether its next
    /// read counts as one the replica could not serve.
    async fn request<T>(
        sent: Option<i64>,
        body: impl Future<Output = T>,
    ) -> (T, PlacementEpoch, ReadConsistency, bool) {
        let placement = Placement::default();
        let read = ReadConsistency::AtLeast(WalPosition::new(7));
        let sent = sent.map(PlacementEpoch);
        let ((output, seen, refused), _) = consistency::scope(
            read,
            scope(sent, placement.clone(), async {
                let output = body.await;
                (
                    output,
                    consistency::current(),
                    consistency::take_refused_read(),
                )
            }),
        )
        .await;
        (output, placement.epoch(), seen, refused)
    }

    #[tokio::test]
    async fn a_token_of_the_tenants_placement_keeps_its_read() {
        let ((), epoch, read, refused) = request(Some(1), async {
            note_placement(&s1(), PlacementEpoch::FIRST);
        })
        .await;
        assert_eq!(epoch, PlacementEpoch::FIRST);
        assert_eq!(read, ReadConsistency::AtLeast(WalPosition::new(7)));
        assert!(!refused);
    }

    #[tokio::test]
    async fn a_token_of_another_placement_reads_the_primary() {
        for (sent, placed) in [(1, 2), (3, 2)] {
            let ((), epoch, read, refused) = request(Some(sent), async {
                note_placement(&s1(), PlacementEpoch(placed));
            })
            .await;
            assert_eq!(epoch, PlacementEpoch(placed));
            assert_eq!(read, ReadConsistency::Primary, "{sent} at {placed}");
            // The replica could not serve it: the first read is counted as the primary's.
            assert!(refused, "{sent} at {placed}");
        }
    }

    #[tokio::test]
    async fn without_routing_or_a_scope_the_placement_is_epoch_1() {
        let ((), epoch, read, refused) = request(Some(2), async {}).await;
        assert_eq!(epoch, PlacementEpoch::FIRST);
        assert_eq!(read, ReadConsistency::AtLeast(WalPosition::new(7)));
        assert!(!refused);
        note_placement(&s1(), PlacementEpoch(5));
        let placement = Placement::default();
        assert_eq!(placement.token(WalPosition::new(1)).to_string(), "e1:0/1");
        assert_eq!(placement.shard(), None);
    }

    #[tokio::test]
    async fn a_request_without_a_token_records_the_placement_only() {
        let ((), epoch, read, refused) = request(None, async {
            note_placement(&s1(), PlacementEpoch(4));
        })
        .await;
        assert_eq!(epoch, PlacementEpoch(4));
        assert_eq!(read, ReadConsistency::AtLeast(WalPosition::new(7)));
        assert!(!refused);
    }

    #[test]
    fn the_placement_names_the_shard_the_token_position_comes_from() {
        let placement = Placement::default();
        placement.note(&s1(), PlacementEpoch(3));
        assert_eq!(placement.shard(), Some(s1()));
        assert_eq!(placement.token(WalPosition::new(1)).to_string(), "e3:0/1");
    }
}
