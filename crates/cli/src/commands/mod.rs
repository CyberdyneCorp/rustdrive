//! The command handlers, one file per command family; `lib.rs` dispatches to them. Each takes
//! its parsed arguments, the run's [`Context`](crate::session::Context) and the streams, and
//! returns how it ended.

pub mod audit;
pub mod auth;
pub mod changes;
pub mod cp;
pub mod insights;
pub mod link;
pub mod ls;
pub mod meta;
pub mod mv;
pub mod request;
pub mod rm;
pub mod share;
pub mod sync;
pub mod usage;

use std::time::Duration;

use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

use crate::exit::{Exit, Failure};

/// An ID argument such as a permission, link or request ID; `what` names it in the error.
pub(crate) fn parse_id(what: &str, value: &str) -> Result<Uuid, Failure> {
    value
        .parse()
        .map_err(|_| Failure::new(Exit::Usage, format!("`{value}` is not a {what} ID")))
}

/// The instant `lifetime` from now, for `--expires`.
pub(crate) fn expiry(lifetime: Option<Duration>) -> Result<Option<OffsetDateTime>, Failure> {
    lifetime
        .map(|lifetime| {
            OffsetDateTime::now_utc()
                .checked_add(lifetime.try_into().unwrap_or(time::Duration::MAX))
                .ok_or_else(|| Failure::new(Exit::Usage, "the lifetime is too long"))
        })
        .transpose()
}

/// How long before its expiry a link or file request shows as `expiring`.
const EXPIRING_SOON: time::Duration = time::Duration::days(7);

/// The status word of something that expires at `expires_at`: `expired`, `expiring` (within
/// [`EXPIRING_SOON`]) or `live`.
pub(crate) fn expiry_status(
    expires_at: Option<OffsetDateTime>,
    now: OffsetDateTime,
    live: &'static str,
) -> &'static str {
    match expires_at {
        Some(at) if at <= now => "expired",
        Some(at) if at - now <= EXPIRING_SOON => "expiring",
        _ => live,
    }
}

/// An instant as people and scripts read it (RFC 3339), or `never`.
pub(crate) fn when(at: Option<OffsetDateTime>) -> String {
    at.and_then(|at| at.format(&Rfc3339).ok())
        .unwrap_or_else(|| "never".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiries_are_expired_expiring_or_live() {
        let now = OffsetDateTime::UNIX_EPOCH;
        let status = |days: Option<i64>| {
            expiry_status(days.map(|d| now + time::Duration::days(d)), now, "active")
        };
        assert_eq!(status(None), "active");
        assert_eq!(status(Some(30)), "active");
        assert_eq!(status(Some(7)), "expiring");
        assert_eq!(status(Some(0)), "expired");
        assert_eq!(status(Some(-1)), "expired");
    }
}
