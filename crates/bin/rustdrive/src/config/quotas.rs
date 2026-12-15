//! `quotas.*` and `usage.*` (change `quotas-usage-metering`, decision Q20): the plan table and
//! its source, the level policy, the plan sync's pace, and the reconcile's.

use std::collections::BTreeMap;

use rustdrive_application::quota::{PlanLimits, QuotaSettings};
use rustdrive_domain::{LevelPolicy, PlanName};
use serde::{Deserialize, Serialize};

use super::ConfigError;

/// Where tenants' plans come from (Q4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PlanSource {
    /// An operator records each tenant's plan (`rustdrive admin quota plan`); the default.
    #[default]
    Operator,
    /// The organization's current `rustdrive` entitlement in Pyloros.
    Pyloros,
}

/// One plan's limits (`quotas.plans.<plan>`).
#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PlanConfig {
    pub storage_bytes: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct QuotasConfig {
    pub plan_source: PlanSource,
    /// The Pyloros product whose entitlements name plans.
    pub product_key: String,
    /// The plan table; empty: usage is metered and nothing is limited.
    pub plans: BTreeMap<String, PlanConfig>,
    /// The plan of a tenant without a current entitlement; one of `plans` when any is set.
    pub fallback_plan: String,
    pub warning_levels: Vec<u8>,
    pub hysteresis_percent: u8,
    pub sync_interval_seconds: u64,
    pub sync_concurrency: u64,
    pub sync_timeout_ms: u64,
    pub sync_stale_alert_seconds: u64,
}

impl Default for QuotasConfig {
    fn default() -> Self {
        Self {
            plan_source: PlanSource::Operator,
            product_key: "rustdrive".into(),
            plans: BTreeMap::new(),
            fallback_plan: "free".into(),
            warning_levels: vec![80, 95],
            hysteresis_percent: 2,
            sync_interval_seconds: 900,
            sync_concurrency: 4,
            sync_timeout_ms: 5000,
            sync_stale_alert_seconds: 3600,
        }
    }
}

/// A stored byte count is a `bigint`.
const MAX_BYTES: u64 = i64::MAX.unsigned_abs();

impl QuotasConfig {
    /// The use-case view; call after [`Self::ensure_valid`].
    pub fn settings(&self) -> QuotaSettings {
        let plans = self
            .plans
            .iter()
            .filter_map(|(name, plan)| {
                let limits = PlanLimits {
                    storage_bytes: plan.storage_bytes,
                };
                PlanName::parse(name).ok().map(|name| (name, limits))
            })
            .collect();
        let defaults = QuotaSettings::default();
        QuotaSettings {
            plans,
            fallback_plan: PlanName::parse(&self.fallback_plan).unwrap_or(defaults.fallback_plan),
            levels: self.levels().unwrap_or(defaults.levels),
        }
    }

    fn levels(&self) -> Result<LevelPolicy, ConfigError> {
        LevelPolicy::new(self.warning_levels.clone(), self.hysteresis_percent).map_err(|e| {
            ConfigError::Invalid(format!(
                "quotas.warning_levels and quotas.hysteresis_percent: {e}"
            ))
        })
    }

    /// The bounds checked at startup, as `(key, value, min, max)`.
    pub fn limits(&self) -> [(&'static str, u64, u64, u64); 4] {
        [
            (
                "quotas.sync_interval_seconds",
                self.sync_interval_seconds,
                60,
                24 * 60 * 60,
            ),
            ("quotas.sync_concurrency", self.sync_concurrency, 1, 64),
            ("quotas.sync_timeout_ms", self.sync_timeout_ms, 100, 60_000),
            (
                "quotas.sync_stale_alert_seconds",
                self.sync_stale_alert_seconds,
                60,
                7 * 24 * 60 * 60,
            ),
        ]
    }

    /// Plan names, sizes, the fallback plan, the product key and the level policy.
    pub fn ensure_valid(&self) -> Result<(), ConfigError> {
        let invalid = |msg: String| Err(ConfigError::Invalid(msg));
        for (name, plan) in &self.plans {
            if PlanName::parse(name).is_err() {
                return invalid(format!(
                    "quotas.plans.{name}: {}",
                    rustdrive_domain::quota::InvalidPlanName
                ));
            }
            if plan.storage_bytes > MAX_BYTES {
                return invalid(format!(
                    "quotas.plans.{name}.storage_bytes must be at most {MAX_BYTES}"
                ));
            }
        }
        if PlanName::parse(&self.fallback_plan).is_err() {
            return invalid(format!(
                "quotas.fallback_plan {:?} is not a valid plan name",
                self.fallback_plan
            ));
        }
        if !self.plans.is_empty() && !self.plans.contains_key(&self.fallback_plan) {
            return invalid(format!(
                "quotas.fallback_plan {:?} must be one of quotas.plans",
                self.fallback_plan
            ));
        }
        if PlanName::parse(&self.product_key).is_err() {
            return invalid("quotas.product_key must be a Pyloros product key".into());
        }
        self.levels().map(|_| ())
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct UsageConfig {
    pub reconcile_interval_seconds: u64,
    pub reconcile_timeout_seconds: u64,
    pub snapshot_retention_days: u64,
}

impl Default for UsageConfig {
    fn default() -> Self {
        Self {
            reconcile_interval_seconds: 6 * 60 * 60,
            reconcile_timeout_seconds: 300,
            snapshot_retention_days: 400,
        }
    }
}

impl UsageConfig {
    /// The bounds checked at startup, as `(key, value, min, max)`.
    pub fn limits(&self) -> [(&'static str, u64, u64, u64); 3] {
        [
            (
                "usage.reconcile_interval_seconds",
                self.reconcile_interval_seconds,
                300,
                7 * 24 * 60 * 60,
            ),
            (
                "usage.reconcile_timeout_seconds",
                self.reconcile_timeout_seconds,
                10,
                3600,
            ),
            (
                "usage.snapshot_retention_days",
                self.snapshot_retention_days,
                1,
                3650,
            ),
        ]
    }
}

#[cfg(test)]
#[allow(clippy::result_large_err, reason = "figment::Jail's closure signature")]
mod tests {
    use figment::Jail;

    use crate::config::Config;

    fn invalid(jail: &mut Jail, vars: &[(&str, &str)]) -> String {
        jail.clear_env();
        for (key, value) in vars {
            jail.set_env(key, value);
        }
        Config::load(None)
            .and_then(|c| c.ensure_quota_settings())
            .unwrap_err()
            .to_string()
    }

    #[test]
    fn quota_settings_have_their_defaults() {
        Jail::expect_with(|_| {
            let c = Config::load(None).unwrap();
            c.ensure_quota_settings().unwrap();
            let q = &c.quotas;
            assert_eq!(q.plan_source, super::PlanSource::Operator);
            assert_eq!(q.product_key, "rustdrive");
            assert_eq!(q.fallback_plan, "free");
            assert_eq!(q.warning_levels, vec![80, 95]);
            assert_eq!(q.hysteresis_percent, 2);
            assert_eq!(q.sync_interval_seconds, 900);
            assert_eq!(q.sync_concurrency, 4);
            assert_eq!(q.sync_timeout_ms, 5000);
            assert_eq!(q.sync_stale_alert_seconds, 3600);
            assert_eq!(c.usage.reconcile_interval_seconds, 21_600);
            assert_eq!(c.usage.reconcile_timeout_seconds, 300);
            assert_eq!(c.usage.snapshot_retention_days, 400);
            let settings = c.app_settings().quotas;
            assert!(!settings.enforced(), "no plans: nothing is limited");
            assert_eq!(settings.levels, rustdrive_domain::LevelPolicy::default());
            Ok(())
        });
    }

    #[test]
    fn plans_and_levels_come_from_the_environment() {
        Jail::expect_with(|jail| {
            jail.set_env("RUSTDRIVE_QUOTAS__PLAN_SOURCE", "pyloros");
            jail.set_env("RUSTDRIVE_QUOTAS__PLANS__FREE__STORAGE_BYTES", "1000");
            jail.set_env("RUSTDRIVE_QUOTAS__PLANS__PRO__STORAGE_BYTES", "5000");
            jail.set_env("RUSTDRIVE_QUOTAS__WARNING_LEVELS", "[70, 90]");
            jail.set_env("RUSTDRIVE_QUOTAS__HYSTERESIS_PERCENT", "5");
            jail.set_env("RUSTDRIVE_USAGE__SNAPSHOT_RETENTION_DAYS", "30");
            let c = Config::load(None).unwrap();
            c.ensure_quota_settings().unwrap();
            assert_eq!(c.quotas.plan_source, super::PlanSource::Pyloros);
            assert_eq!(c.usage.snapshot_retention_days, 30);
            let settings = c.app_settings().quotas;
            let pro = rustdrive_domain::PlanName::parse("pro").unwrap();
            assert_eq!(settings.limit_of(&pro), Some(5000));
            assert_eq!(settings.initial_plan().limit_bytes, Some(1000));
            assert_eq!(settings.levels.warnings(), [70, 90]);
            assert_eq!(settings.levels.hysteresis(), 5);
            Ok(())
        });
    }

    #[test]
    fn each_invalid_quota_setting_is_refused() {
        Jail::expect_with(|jail| {
            let cases: &[(&[(&str, &str)], &str)] = &[
                (
                    &[("RUSTDRIVE_QUOTAS__PLANS__PRO__STORAGE_BYTES", "10")],
                    "quotas.fallback_plan",
                ),
                (
                    &[("RUSTDRIVE_QUOTAS__PLANS__PRO__STORAGE_BYTES", "10")],
                    "must be one of quotas.plans",
                ),
                (
                    &[("RUSTDRIVE_QUOTAS__FALLBACK_PLAN", "Free Plan")],
                    "quotas.fallback_plan",
                ),
                (
                    &[
                        ("RUSTDRIVE_QUOTAS__FALLBACK_PLAN", "free"),
                        (
                            "RUSTDRIVE_QUOTAS__PLANS__FREE__STORAGE_BYTES",
                            "9223372036854775808",
                        ),
                    ],
                    "quotas.plans.free.storage_bytes",
                ),
                (
                    &[
                        ("RUSTDRIVE_QUOTAS__FALLBACK_PLAN", "-pro"),
                        ("RUSTDRIVE_QUOTAS__PLANS__-PRO__STORAGE_BYTES", "10"),
                    ],
                    "quotas.plans.-pro",
                ),
                (
                    &[("RUSTDRIVE_QUOTAS__PRODUCT_KEY", "")],
                    "quotas.product_key",
                ),
                (
                    &[("RUSTDRIVE_QUOTAS__WARNING_LEVELS", "[95, 80]")],
                    "quotas.warning_levels",
                ),
                (
                    &[("RUSTDRIVE_QUOTAS__WARNING_LEVELS", "[100]")],
                    "quotas.warning_levels",
                ),
                (
                    &[("RUSTDRIVE_QUOTAS__HYSTERESIS_PERCENT", "21")],
                    "quotas.hysteresis_percent",
                ),
                (
                    &[("RUSTDRIVE_QUOTAS__SYNC_INTERVAL_SECONDS", "59")],
                    "quotas.sync_interval_seconds",
                ),
                (
                    &[("RUSTDRIVE_QUOTAS__SYNC_CONCURRENCY", "0")],
                    "quotas.sync_concurrency",
                ),
                (
                    &[("RUSTDRIVE_QUOTAS__SYNC_TIMEOUT_MS", "60001")],
                    "quotas.sync_timeout_ms",
                ),
                (
                    &[("RUSTDRIVE_QUOTAS__SYNC_STALE_ALERT_SECONDS", "1")],
                    "quotas.sync_stale_alert_seconds",
                ),
                (
                    &[("RUSTDRIVE_USAGE__RECONCILE_INTERVAL_SECONDS", "299")],
                    "usage.reconcile_interval_seconds",
                ),
                (
                    &[("RUSTDRIVE_USAGE__RECONCILE_TIMEOUT_SECONDS", "3601")],
                    "usage.reconcile_timeout_seconds",
                ),
                (
                    &[("RUSTDRIVE_USAGE__SNAPSHOT_RETENTION_DAYS", "0")],
                    "usage.snapshot_retention_days",
                ),
            ];
            for (vars, expected) in cases {
                let err = invalid(jail, vars);
                assert!(err.contains(expected), "{vars:?}: {err}");
            }
            let err = invalid(jail, &[("RUSTDRIVE_QUOTAS__PLAN_SOURCE", "ldap")]);
            assert!(err.contains("plan_source"), "{err}");
            Ok(())
        });
    }
}
