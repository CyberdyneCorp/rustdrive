//! Read-your-writes with read replicas (docs/api/conventions.md, "Consistency tokens"): a
//! server with a replica answers a request that wrote with `X-Rustdrive-Consistency`, a token
//! such as `e2:16/B374D848`: the tenant's placement epoch and a WAL position. The client keeps
//! the latest token it has received and sends it on every request, so its reads see its own
//! writes. A client (and its clones) share one token; a server without a replica sends none,
//! and the client then sends none.
//!
//! Tokens are opaque to callers; the client only orders them. A later epoch wins whatever its
//! position (the tenant moved, and positions of different shards do not compare), and a phase-7
//! token, a bare WAL position, is epoch 1.

use std::sync::{Arc, Mutex, PoisonError};

use reqwest::header::HeaderMap;
use rustdrive_api_types::headers;

/// The latest token received, shared by a client and its clones.
#[derive(Debug, Clone, Default)]
pub(crate) struct ConsistencyToken(Arc<Mutex<Option<Token>>>);

#[derive(Debug, Clone)]
struct Token {
    order: Order,
    text: String,
}

/// A token as `(epoch, position)`, compared in that order.
type Order = (u64, u64);

impl ConsistencyToken {
    /// The token to send, if any was received.
    pub(crate) fn current(&self) -> Option<String> {
        self.lock().as_ref().map(|t| t.text.clone())
    }

    /// Keeps the response's token if it is past the current one. Responses can arrive out of
    /// order; an older token would weaken the next read. A malformed token is ignored.
    pub(crate) fn observe(&self, headers: &HeaderMap) {
        let Some(text) = headers
            .get(headers::CONSISTENCY)
            .and_then(|v| v.to_str().ok())
        else {
            return;
        };
        let Some(order) = parse(text) else {
            return;
        };
        let mut current = self.lock();
        if current.as_ref().is_none_or(|t| order > t.order) {
            *current = Some(Token {
                order,
                text: text.to_owned(),
            });
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Token>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// `e{epoch}:{lsn}` (the epoch a positive decimal number), or a bare `{lsn}` at epoch 1.
fn parse(token: &str) -> Option<Order> {
    match token.split_once(':') {
        Some((epoch, position)) => Some((parse_epoch(epoch)?, parse_position(position)?)),
        None => Some((1, parse_position(token)?)),
    }
}

/// `e` and 1 to 19 decimal digits without a leading zero, at most `i64::MAX` (the server's
/// epoch type).
fn parse_epoch(text: &str) -> Option<u64> {
    let digits = text.strip_prefix('e')?;
    let decimal = (1..=19).contains(&digits.len())
        && !digits.starts_with('0')
        && digits.bytes().all(|b| b.is_ascii_digit());
    let epoch = digits.parse::<i64>().ok().filter(|_| decimal)?;
    u64::try_from(epoch).ok()
}

/// A WAL position `XXXXXXXX/XXXXXXXX` (1 to 8 hex digits per half) as one number.
fn parse_position(token: &str) -> Option<u64> {
    let (high, low) = token.split_once('/')?;
    let half = |part: &str| {
        let hex = (1..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_hexdigit());
        hex.then(|| u32::from_str_radix(part, 16).ok()).flatten()
    };
    Some((u64::from(half(high)?) << 32) | u64::from(half(low)?))
}

#[cfg(test)]
mod tests {
    use reqwest::header::HeaderValue;

    use super::*;

    fn response(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(headers::CONSISTENCY, HeaderValue::from_str(token).unwrap());
        headers
    }

    #[test]
    fn keeps_the_greatest_token_and_shares_it_between_clones() {
        let token = ConsistencyToken::default();
        let clone = token.clone();
        assert_eq!(token.current(), None);
        token.observe(&response("e1:0/FF"));
        clone.observe(&response("e1:1/0"));
        token.observe(&response("e1:0/FFFFFFFF"));
        token.observe(&HeaderMap::new());
        assert_eq!(token.current().as_deref(), Some("e1:1/0"));
        assert_eq!(clone.current().as_deref(), Some("e1:1/0"));
    }

    /// After a move the new shard's positions may be lower: the later epoch still wins, and an
    /// earlier epoch's token, however far along, does not replace it.
    #[test]
    fn a_later_epoch_wins_whatever_its_position() {
        let token = ConsistencyToken::default();
        token.observe(&response("e1:FF/0"));
        token.observe(&response("e2:0/1"));
        assert_eq!(token.current().as_deref(), Some("e2:0/1"));
        token.observe(&response("e1:FFFFFFFF/FFFFFFFF"));
        token.observe(&response("FFFFFFFF/FFFFFFFF"));
        assert_eq!(token.current().as_deref(), Some("e2:0/1"));
    }

    /// A phase-7 server's tokens (no epoch) are epoch 1 and are echoed as received.
    #[test]
    fn a_phase_7_token_is_epoch_1() {
        let token = ConsistencyToken::default();
        token.observe(&response("16/B374D848"));
        assert_eq!(token.current().as_deref(), Some("16/B374D848"));
        token.observe(&response("e1:16/B374D849"));
        assert_eq!(token.current().as_deref(), Some("e1:16/B374D849"));
        assert_eq!(parse("16/B374D848"), Some((1, 0x16_B374_D848)));
        assert_eq!(parse("e2:16/B374D848"), Some((2, 0x16_B374_D848)));
    }

    #[test]
    fn ignores_malformed_tokens() {
        let token = ConsistencyToken::default();
        let bad = [
            "",
            "12",
            "g/1",
            "1/2/3",
            "123456789/0",
            "+1/1",
            "e0:0/1",
            "e:0/1",
            "e01:0/1",
            "2:0/1",
            "e1:",
            "e1:e1:0/1",
            "e9999999999999999999:0/1",
        ];
        for bad in bad {
            token.observe(&response(bad));
        }
        assert_eq!(token.current(), None);
    }
}
