//! One handler file per command group; each takes its parsed arguments, the global options and
//! the streams, and returns how it ended.

pub mod audit;
pub mod changes;
pub mod link;
pub mod request;
pub mod share;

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

/// An instant as people and scripts read it (RFC 3339), or `never`.
pub(crate) fn when(at: Option<OffsetDateTime>) -> String {
    at.and_then(|at| at.format(&Rfc3339).ok())
        .unwrap_or_else(|| "never".to_owned())
}
