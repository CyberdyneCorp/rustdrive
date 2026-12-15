//! The quota and usage metrics (`deploy/observability/metrics.yaml`, quotas task 3.8).
//!
//! The plan sync and the reconcile record theirs on the worker that leads them; their gauges
//! describe the holder's last pass, and a node that stops holding the lock resets them to zero,
//! so `max()` over the nodes reads the current holder's value (as the GC gauges do). The
//! refusal counter is the interfaces' to increment where they answer an error
//! ([`count_refusal`]); a file request's anonymous refusal is counted where its figures are
//! dropped.

use std::time::Duration;

use metrics::{counter, describe_counter, describe_gauge, describe_histogram, gauge, histogram};
use rustdrive_domain::QuotaScope;

use crate::error::AppError;
use crate::ports::DirectoryError;

pub const REFUSALS: &str = "rustdrive_quota_refusals_total";
pub const SYNC_FAILURES: &str = "rustdrive_quota_plan_sync_failures_total";
pub const SYNC_AGE: &str = "rustdrive_quota_plan_sync_age_seconds";
pub const UNKNOWN_PLAN_TENANTS: &str = "rustdrive_quota_unknown_plan_tenants";
pub const DRIFT_BYTES: &str = "rustdrive_usage_drift_bytes";
pub const CORRECTIONS: &str = "rustdrive_usage_corrections_total";
pub const RECONCILE_SECONDS: &str = "rustdrive_usage_reconcile_seconds";

/// Buckets of [`DRIFT_BYTES`], in bytes (the contract's): a kilobyte to a terabyte.
pub const DRIFT_BUCKETS: &[f64] = &[1e3, 1e6, 1e8, 1e9, 1e10, 1e11, 1e12];
/// Buckets of [`RECONCILE_SECONDS`] (the contract's), up to the default 300 s timeout.
pub const RECONCILE_BUCKETS: &[f64] = &[0.01, 0.05, 0.1, 0.5, 1.0, 5.0, 15.0, 60.0, 300.0];

const SCOPES: [QuotaScope; 2] = [QuotaScope::Tenant, QuotaScope::User];

/// Describes the worker's quota metrics and records them at zero, so a worker's `/metrics`
/// lists them before the first pass.
pub fn register_worker_metrics() {
    describe_counter!(
        SYNC_FAILURES,
        "Plan lookups that failed and kept the tenant's cached plan, by reason"
    );
    describe_gauge!(
        SYNC_AGE,
        metrics::Unit::Seconds,
        "Age of the oldest successful plan sync among the shard's tenants"
    );
    describe_gauge!(
        UNKNOWN_PLAN_TENANTS,
        "Tenants whose current entitlements name only plans missing from the plan table"
    );
    describe_histogram!(
        DRIFT_BYTES,
        metrics::Unit::Bytes,
        "Absolute drift the reconcile corrected, per corrected scope"
    );
    describe_counter!(
        CORRECTIONS,
        "Usage counters the reconcile corrected, by scope"
    );
    describe_histogram!(
        RECONCILE_SECONDS,
        metrics::Unit::Seconds,
        "Duration of one tenant's usage reconcile"
    );
    for reason in DirectoryError::REASONS {
        counter!(SYNC_FAILURES, "reason" => reason).absolute(0);
    }
    for scope in SCOPES {
        counter!(CORRECTIONS, "scope" => scope.as_str()).absolute(0);
    }
    clear_sync_gauges();
}

/// Counts one plan lookup that failed.
pub(crate) fn record_sync_failure(error: &DirectoryError) {
    counter!(SYNC_FAILURES, "reason" => error.reason()).increment(1);
}

/// The holder's view of the shard after a pass.
pub(crate) fn record_sync_health(oldest_age: Duration, unknown_plan: u64) {
    gauge!(SYNC_AGE).set(oldest_age.as_secs_f64());
    #[allow(clippy::cast_precision_loss, reason = "a tenant count")]
    gauge!(UNKNOWN_PLAN_TENANTS).set(unknown_plan as f64);
}

/// A node that no longer holds `quotas.plan_sync` stops reporting.
pub fn clear_sync_gauges() {
    gauge!(SYNC_AGE).set(0.0);
    gauge!(UNKNOWN_PLAN_TENANTS).set(0.0);
}

/// Records one corrected scope and its absolute drift in bytes.
pub(crate) fn record_correction(scope: QuotaScope, drift_bytes: u64) {
    counter!(CORRECTIONS, "scope" => scope.as_str()).increment(1);
    #[allow(clippy::cast_precision_loss, reason = "a histogram sample")]
    histogram!(DRIFT_BYTES, "scope" => scope.as_str()).record(drift_bytes as f64);
}

/// Records one tenant's reconcile duration.
pub(crate) fn record_reconcile_duration(took: Duration) {
    histogram!(RECONCILE_SECONDS).record(took.as_secs_f64());
}

/// Counts one refused write on `interface` (`api`, `s3`, `dav`, `mcp`, `share`).
pub fn record_refusal(interface: &'static str, scope: QuotaScope) {
    counter!(REFUSALS, "interface" => interface, "scope" => scope.as_str()).increment(1);
}

/// Counts `err` on `interface` when it is a quota refusal with its figures; any other error,
/// or one whose figures were dropped (already counted), counts nothing.
pub fn count_refusal(interface: &'static str, err: &AppError) {
    if let Some(refusal) = err.quota_refusal() {
        record_refusal(interface, refusal.scope);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(name, has a condition, buckets)` of each contract metric owned by `quotas`.
    fn contract() -> Vec<(String, bool, Option<Vec<f64>>)> {
        let text = include_str!("../../../../deploy/observability/metrics.yaml");
        text.split("\n  - name: ")
            .skip(1)
            .filter(|entry| entry.lines().any(|l| l.trim() == "owner: quotas"))
            .map(|entry| {
                let name = entry.lines().next().unwrap().trim().to_owned();
                let buckets = entry
                    .lines()
                    .find_map(|l| l.trim().strip_prefix("buckets: "))
                    .map(|list| {
                        list.trim_matches(['[', ']'])
                            .split(", ")
                            .map(|b| b.parse().unwrap())
                            .collect()
                    });
                (name, entry.contains("\n    condition:"), buckets)
            })
            .collect()
    }

    #[test]
    fn the_worker_exposes_every_unconditional_quota_metric_from_registration() {
        let contract = contract();
        let names: Vec<&str> = contract.iter().map(|(n, _, _)| n.as_str()).collect();
        let mut ours = vec![
            REFUSALS,
            SYNC_FAILURES,
            SYNC_AGE,
            UNKNOWN_PLAN_TENANTS,
            DRIFT_BYTES,
            CORRECTIONS,
            RECONCILE_SECONDS,
        ];
        ours.sort_unstable();
        let mut listed = names.clone();
        listed.sort_unstable();
        assert_eq!(listed, ours, "the contract lists exactly the quota metrics");

        let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
        metrics::with_local_recorder(&recorder, register_worker_metrics);
        let rendered = recorder.handle().render();
        for (name, conditional, _) in &contract {
            let exposed = rendered.lines().any(|l| l.starts_with(name.as_str()));
            let worker = *name != REFUSALS;
            assert_eq!(exposed, worker && !conditional, "{name}");
        }
    }

    #[test]
    fn only_a_refusal_with_its_figures_is_counted() {
        let refusal = rustdrive_domain::Refusal {
            scope: QuotaScope::User,
            limit_bytes: 10,
            used_bytes: 9,
            required_bytes: 5,
        };
        let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
        metrics::with_local_recorder(&recorder, || {
            count_refusal("s3", &AppError::quota_exceeded(refusal));
            count_refusal("s3", &AppError::quota_exceeded_anonymous());
            count_refusal("s3", &AppError::not_found());
        });
        let rendered = recorder.handle().render();
        let line = |l: &&str| l.starts_with(REFUSALS);
        let lines: Vec<&str> = rendered.lines().filter(line).collect();
        assert_eq!(lines.len(), 1, "{rendered}");
        assert!(lines[0].contains("interface=\"s3\""), "{rendered}");
        assert!(lines[0].contains("scope=\"user\""), "{rendered}");
        assert!(lines[0].ends_with(" 1"), "{rendered}");
    }

    #[test]
    fn the_histogram_buckets_are_the_contracts() {
        for (name, _, buckets) in contract() {
            let expected: Option<&[f64]> = match name.as_str() {
                DRIFT_BYTES => Some(DRIFT_BUCKETS),
                RECONCILE_SECONDS => Some(RECONCILE_BUCKETS),
                _ => None,
            };
            assert_eq!(buckets.as_deref(), expected, "{name}");
        }
    }
}
