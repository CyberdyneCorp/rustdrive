//! Authorization: the interim drive-membership rule (design D5) over Postgres. Phase 2 swaps in
//! the Pyloros `ReBAC` adapter here; see `docs/authz.md`.

use std::sync::Arc;

use rustdrive_application::ports::AuthzPort;
use rustdrive_postgres::{Database, PgAuthz};

pub fn authz(db: &Database) -> Arc<dyn AuthzPort> {
    Arc::new(PgAuthz::new(db))
}
