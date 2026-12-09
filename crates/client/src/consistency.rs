//! Read-your-writes with read replicas (docs/api/conventions.md, "Consistency tokens"): a
//! server with a replica answers a request that wrote with `X-Rustdrive-Consistency`, a WAL
//! position such as `16/B374D848`. The client keeps the greatest position it has received and
//! sends it on every request, so its reads see its own writes. A client (and its clones) share
//! one token; a server without a replica sends none, and the client then sends none.

use std::sync::{Arc, Mutex, PoisonError};

use reqwest::header::HeaderMap;
use rustdrive_api_types::headers;

/// The greatest token received, shared by a client and its clones.
#[derive(Debug, Clone, Default)]
pub(crate) struct ConsistencyToken(Arc<Mutex<Option<Token>>>);

#[derive(Debug, Clone)]
struct Token {
    position: u64,
    text: String,
}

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
        let Some(position) = parse(text) else {
            return;
        };
        let mut current = self.lock();
        if current.as_ref().is_none_or(|t| position > t.position) {
            *current = Some(Token {
                position,
                text: text.to_owned(),
            });
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Token>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A WAL position `XXXXXXXX/XXXXXXXX` (1 to 8 hex digits per half) as one number.
fn parse(token: &str) -> Option<u64> {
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
        token.observe(&response("0/FF"));
        clone.observe(&response("1/0"));
        token.observe(&response("0/FFFFFFFF"));
        token.observe(&HeaderMap::new());
        assert_eq!(token.current().as_deref(), Some("1/0"));
        assert_eq!(clone.current().as_deref(), Some("1/0"));
    }

    #[test]
    fn ignores_malformed_tokens() {
        let token = ConsistencyToken::default();
        for bad in ["", "12", "g/1", "1/2/3", "123456789/0", "+1/1"] {
            token.observe(&response(bad));
        }
        assert_eq!(token.current(), None);
        assert_eq!(parse("16/B374D848"), Some(0x16_B374_D848));
    }
}
