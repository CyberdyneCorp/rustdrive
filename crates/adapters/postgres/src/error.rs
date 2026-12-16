//! Mapping sqlx errors to [`AppError`] without leaking connection strings.

use rustdrive_application::AppError;

/// SQLSTATE raised by `rustdrive_enter_tenant` (migration 1106) when this shard does not hold
/// the tenant: importing, departed, unknown, or held at an older placement epoch.
const TENANT_NOT_HERE: &str = "RD001";

/// SQLSTATE `read_only_sql_transaction`: a write in a transaction the gate made read-only
/// because the tenant is fenced for a move.
const READ_ONLY_TRANSACTION: &str = "25006";

/// SQLSTATE raised by the retention triggers (migration 1401): the statement would delete, or
/// make unreadable, content under a legal hold or a minimum retention.
const RETAINED: &str = "RD002";

/// A failed query as an [`AppError`]: connection trouble is `unavailable` (retryable), the
/// tenant gate's refusals are `tenant_not_here` (the router retries once) and `tenant_moving`
/// (a write while the tenant is fenced), the retention triggers' is `retained`, anything else
/// `internal`. Repositories map expected constraint violations (such as a unique index meaning
/// `name_conflict`) themselves before falling back to this.
#[allow(
    clippy::needless_pass_by_value,
    reason = "shaped for `map_err(db_err)`"
)]
pub(crate) fn db_err(err: sqlx::Error) -> AppError {
    let message = redact(&err);
    match &err {
        sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed | sqlx::Error::Io(_) => {
            AppError::unavailable("the database is unavailable").with_source(message)
        }
        sqlx::Error::Database(db) => match db.code().as_deref() {
            Some(TENANT_NOT_HERE) => AppError::tenant_not_here().with_source(message),
            Some(READ_ONLY_TRANSACTION) => AppError::tenant_moving().with_source(message),
            Some(RETAINED) => AppError::retained().with_source(message),
            _ => AppError::internal(message),
        },
        _ => AppError::internal(message),
    }
}

/// sqlx errors can echo the connection string; keep only the error kind.
pub(crate) fn redact(err: &sqlx::Error) -> String {
    match err {
        sqlx::Error::Database(db) => format!("database error {}", db.code().unwrap_or_default()),
        sqlx::Error::Io(io) => format!("i/o error: {}", io.kind()),
        sqlx::Error::PoolTimedOut => "pool timed out".into(),
        sqlx::Error::Configuration(_) => "invalid database configuration".into(),
        other => {
            let text = other.to_string();
            // Drop anything that looks like a URL with credentials.
            if text.contains("://") {
                "database error".into()
            } else {
                text
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_application::ErrorCode;

    #[test]
    fn pool_exhaustion_is_retryable_and_other_errors_are_internal() {
        assert_eq!(
            db_err(sqlx::Error::PoolTimedOut).code(),
            ErrorCode::Unavailable
        );
        assert_eq!(db_err(sqlx::Error::RowNotFound).code(), ErrorCode::Internal);
    }

    #[test]
    fn configuration_errors_are_redacted() {
        let err = sqlx::Error::Configuration("postgres://u:hunter2@h/db".into());
        assert!(!redact(&err).contains("hunter2"));
        assert!(!format!("{:?}", db_err(err)).contains("hunter2"));
    }
}
