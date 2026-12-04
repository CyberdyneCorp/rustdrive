//! The shared `ReBAC` contract suite (`rustdrive_application::rebac_contract`) on the Pyloros
//! adapter. The in-memory evaluator runs the identical list in the application crate.
//!
//! Skipped unless `RUSTDRIVE_TEST_PYLOROS_URL` is set; with `RUSTDRIVE_REQUIRE_PYLOROS` set, a
//! missing setting fails instead. `tests/pyloros/rebac_contract.py` creates the accounts, sets
//! the variables below and runs this test (see docs/pyloros.md):
//!
//! - `RUSTDRIVE_TEST_PYLOROS_CLIENT_ID`, `RUSTDRIVE_TEST_PYLOROS_CLIENT_SECRET`: a client with
//!   the Rustdrive model installed and the `rebac:*` scopes (the dev `rustdrive-service`);
//! - `RUSTDRIVE_TEST_PYLOROS_USERS`: four comma-separated account UUIDs;
//! - `RUSTDRIVE_TEST_PYLOROS_ORG`: an organization whose only member is the first account.
//!
//! Every case writes to fresh object ids and deletes what it wrote, so the suite can run
//! against a shared dev Pyloros.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::ports::RebacError;
use rustdrive_application::rebac_contract::{Accounts, Harness};
use rustdrive_auth_pyloros::{PylorosRebac, PylorosRebacConfig};
use rustdrive_domain::{OrgId, SubjectId};
use secrecy::SecretString;

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn required(name: &str) -> String {
    env(name).unwrap_or_else(|| panic!("RUSTDRIVE_TEST_PYLOROS_URL is set but {name} is not"))
}

fn pyloros() -> Option<Harness> {
    let Some(url) = env("RUSTDRIVE_TEST_PYLOROS_URL") else {
        assert!(
            env("RUSTDRIVE_REQUIRE_PYLOROS").is_none(),
            "RUSTDRIVE_REQUIRE_PYLOROS is set but RUSTDRIVE_TEST_PYLOROS_URL is not"
        );
        eprintln!("skipped: RUSTDRIVE_TEST_PYLOROS_URL is not set");
        return None;
    };
    let secret = SecretString::from(required("RUSTDRIVE_TEST_PYLOROS_CLIENT_SECRET"));
    let mut config =
        PylorosRebacConfig::new(&url, &required("RUSTDRIVE_TEST_PYLOROS_CLIENT_ID"), secret);
    // Tests share one Pyloros and run in parallel; the production bounds are for one call
    // on a quiet service.
    config.request_timeout = Duration::from_secs(30);
    config.write_timeout = Duration::from_secs(30);
    let users: Vec<SubjectId> = required("RUSTDRIVE_TEST_PYLOROS_USERS")
        .split(',')
        .map(|u| SubjectId::new(u.trim()))
        .collect();
    let users: [SubjectId; 4] = users.try_into().expect("four account UUIDs");
    let accounts = Accounts {
        users,
        org: OrgId::new(required("RUSTDRIVE_TEST_PYLOROS_ORG")),
    };
    let rebac = PylorosRebac::new(config).expect("an HTTP client");
    Some(Harness::new(Arc::new(rebac), accounts).with_limit_error(past_a_limit))
}

/// Pyloros answers a check past its hop or work limit with 503; a timeout, a lost connection
/// or another 5xx must not pass a limit case.
fn past_a_limit(error: &RebacError) -> bool {
    matches!(error, RebacError::Unavailable(m) if m.contains("503 Service Unavailable"))
}

rustdrive_application::rebac_contract_tests!(async { pyloros() });
