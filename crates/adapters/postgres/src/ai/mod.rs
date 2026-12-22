//! AI insights (migration 1600): the records per content, the organizations' consent and the
//! daily counts.

mod consent;
mod insights;
mod usage;

use rustdrive_application::AppError;
use rustdrive_domain::AiProviderId;

/// A count for a `bigint` column.
fn to_db(value: u64) -> Result<i64, AppError> {
    i64::try_from(value).map_err(|_| AppError::internal("ai: a count is out of range"))
}

/// A stored count: never negative (checked by the tables).
fn from_db(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn provider_id(stored: &str) -> Result<AiProviderId, AppError> {
    AiProviderId::parse(stored).map_err(AppError::internal)
}
