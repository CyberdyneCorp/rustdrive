//! Authorization: the interim drive-membership rule (design D5) over Postgres. Phase 2 swaps in
//! the Pyloros `ReBAC` adapter here; see `docs/authz.md`.

use std::sync::Arc;

use rustdrive_application::ports::{AuthzPort, RebacPort};
use rustdrive_postgres::{Database, PgAuthz};

use crate::config::Config;

pub fn authz(db: &Database) -> Arc<dyn AuthzPort> {
    Arc::new(PgAuthz::new(db))
}

/// The `ReBAC` graph relationship writes are delivered to: the Pyloros adapter when
/// `authz.backend = "pyloros"`. `None` until that adapter is wired here.
pub fn rebac(_config: &Config) -> Option<Arc<dyn RebacPort>> {
    None
}
