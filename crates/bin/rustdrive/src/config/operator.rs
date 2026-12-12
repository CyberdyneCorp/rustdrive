//! tui-console (K7, K11): `operator.*`, the read-only operator API.
//!
//! Off by default: `/v1/operator/*` is not mounted and nobody holds `drive.operator.read`.
//! When on, `operator.org_id` names the one organization in which that permission counts, and a
//! node refuses to start without it.

use std::time::Duration;

use rustdrive_domain::OrgId;
use serde::{Deserialize, Serialize};

use super::ConfigError;

/// `operator.*`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct OperatorConfig {
    /// Serves `/v1/operator/*` (K11.5).
    pub enabled: bool,
    /// The operator organization: the installation owner's staff organization (K11.3).
    pub org_id: Option<String>,
    /// How long an operator answer is reused for an identical query; 0 turns the cache off.
    pub cache_seconds: u64,
    /// Operator requests per subject and minute.
    pub rate_per_minute: u32,
}

impl Default for OperatorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            org_id: None,
            cache_seconds: 5,
            rate_per_minute: 120,
        }
    }
}

/// The largest `operator.cache_seconds`: answers older than a minute mislead more than they save.
const MAX_CACHE_SECONDS: u64 = 60;

impl OperatorConfig {
    /// The operator organization while the API is on; `None` when it is off.
    pub fn operator_org(&self) -> Option<OrgId> {
        self.enabled
            .then_some(self.org_id.as_deref())
            .flatten()
            .map(OrgId::new)
    }

    pub fn cache_ttl(&self) -> Duration {
        Duration::from_secs(self.cache_seconds)
    }

    /// Refuses an enabled API without its organization, an organization ID with surrounding
    /// whitespace (it would match no token's organization, silently), and out-of-range limits.
    pub fn ensure_valid(&self) -> Result<(), ConfigError> {
        let org_missing = self.org_id.as_deref().is_none_or(|o| o.trim().is_empty());
        if self.enabled && org_missing {
            return Err(ConfigError::Invalid(
                "operator.enabled needs operator.org_id: the organization whose members may \
                 hold drive.operator.read"
                    .into(),
            ));
        }
        if self.org_id.as_deref().is_some_and(|o| o.trim() != o) {
            return Err(ConfigError::Invalid(
                "operator.org_id has leading or trailing whitespace".into(),
            ));
        }
        if self.cache_seconds > MAX_CACHE_SECONDS {
            return Err(ConfigError::Invalid(format!(
                "operator.cache_seconds is at most {MAX_CACHE_SECONDS}"
            )));
        }
        if !(1..=10_000).contains(&self.rate_per_minute) {
            return Err(ConfigError::Invalid(
                "operator.rate_per_minute is between 1 and 10000".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_by_default_with_the_documented_limits() {
        let config = OperatorConfig::default();
        assert!(!config.enabled);
        assert_eq!((config.cache_seconds, config.rate_per_minute), (5, 120));
        assert_eq!(config.operator_org(), None);
        config.ensure_valid().unwrap();
    }

    #[test]
    fn enabled_without_an_organization_is_refused() {
        for org in [None, Some(" ".to_owned())] {
            let config = OperatorConfig {
                enabled: true,
                org_id: org,
                ..OperatorConfig::default()
            };
            let err = config.ensure_valid().unwrap_err().to_string();
            assert!(err.contains("operator.org_id"), "{err}");
        }
    }

    /// Regression: `" ops"` passed the emptiness check and then matched no organization.
    #[test]
    fn an_organization_with_surrounding_whitespace_is_refused() {
        for org in [" ops", "ops ", "ops\n"] {
            let config = OperatorConfig {
                enabled: true,
                org_id: Some(org.to_owned()),
                ..OperatorConfig::default()
            };
            let err = config.ensure_valid().unwrap_err().to_string();
            assert!(err.contains("whitespace"), "{org:?}: {err}");
        }
    }

    #[test]
    fn the_organization_counts_only_while_enabled() {
        let mut config = OperatorConfig {
            org_id: Some("staff".into()),
            ..OperatorConfig::default()
        };
        assert_eq!(config.operator_org(), None);
        config.enabled = true;
        config.ensure_valid().unwrap();
        assert_eq!(config.operator_org(), Some(OrgId::new("staff")));
    }

    #[test]
    fn limits_are_bounded() {
        let long_cache = OperatorConfig {
            cache_seconds: 61,
            ..OperatorConfig::default()
        };
        assert!(long_cache.ensure_valid().is_err());
        let no_rate = OperatorConfig {
            rate_per_minute: 0,
            ..OperatorConfig::default()
        };
        assert!(no_rate.ensure_valid().is_err());
    }
}
