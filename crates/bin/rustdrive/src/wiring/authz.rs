//! Authorization: the interim drive-membership rule (design D5) over Postgres, and the Pyloros
//! `ReBAC` adapter for `authz.backend = "pyloros"`; see `docs/authz.md`.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::ports::{AuthzPort, RebacPort};
use rustdrive_auth_pyloros::{PylorosRebac, PylorosRebacConfig};
use rustdrive_postgres::{Database, PgAuthz};

use crate::config::PylorosAuthzConfig;

pub fn authz(db: &Database) -> Arc<dyn AuthzPort> {
    Arc::new(PgAuthz::new(db))
}

/// The `RebacPort` over Pyloros. `Config::validate` already refused a Pyloros backend without
/// `authz.pyloros.{url,client_id,client_secret}`.
#[allow(
    dead_code,
    reason = "RebacAuthz (W2-AUTHZ) and the outbox (W2-OUTBOX) are built on it"
)]
pub fn pyloros_rebac(config: &PylorosAuthzConfig) -> anyhow::Result<Arc<dyn RebacPort>> {
    let (Some(url), Some(client_id), Some(secret)) = (
        config.url.as_deref(),
        config.client_id.as_deref(),
        config.client_secret.clone(),
    ) else {
        anyhow::bail!("authz.pyloros.url, client_id and client_secret are required");
    };
    let mut adapter = PylorosRebacConfig::new(url, client_id, secret);
    adapter.request_timeout = Duration::from_millis(config.request_timeout_ms);
    adapter.write_timeout = Duration::from_millis(config.write_timeout_ms);
    Ok(Arc::new(PylorosRebac::new(adapter)?))
}

#[cfg(test)]
mod tests {
    use secrecy::SecretString;

    use super::*;

    #[test]
    fn the_pyloros_adapter_needs_its_client() {
        let mut config = PylorosAuthzConfig::default();
        assert!(pyloros_rebac(&config).is_err());
        config.url = Some("http://pyloros:8080".into());
        config.client_id = Some("rustdrive-service".into());
        config.client_secret = Some(SecretString::from("s"));
        assert!(pyloros_rebac(&config).is_ok());
    }
}
