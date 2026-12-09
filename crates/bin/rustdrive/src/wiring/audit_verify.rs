//! Periodic audit-chain verification (phase 7, decision S14).
//!
//! `audit.verify` reads the chain over `database.url` (the API role may read the audit tables,
//! never write them), records its position in `audit_verify_progress` through the same role,
//! and checks checkpoint signatures with the keys `Config::audit_verify_policy` trusts. A
//! failed run is logged and counted in `rustdrive_audit_verify_failures_total{reason}`; a
//! tenant that could not be verified (an error, not a verdict) is logged as a warning.
//!
//! With `database.replica_url` set, the chain is read over the replica first (S14, task 1.9):
//! a run that passes there stands, and a failure or error there is checked again on the
//! primary, so replication lag never raises an alert. The progress rows and the
//! `audit.verify_failed` events stay on the primary.

use std::sync::Arc;

use rustdrive_application::AppError;
use rustdrive_application::audit::{
    Broken, FailureReason, PeriodicVerify, PeriodicVerifyPorts, VerifyFailures,
};
use rustdrive_application::jobs::JobRegistry;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_domain::TenantId;
use rustdrive_postgres::{Database, PgAuditLog, PgAuditVerifyProgress};

use crate::config::Config;

/// Failed verification runs, by reason (deploy/observability/metrics.yaml).
pub const FAILURES: &str = "rustdrive_audit_verify_failures_total";

/// Registers `audit.verify`, which verifies each tenant's chain from its last verified entry
/// every 15 minutes.
pub fn register(registry: &mut JobRegistry, config: &Config, db: &Database) -> anyhow::Result<()> {
    registry.register_singleton(Arc::new(verifier(config, db)))?;
    Ok(())
}

fn verifier(config: &Config, db: &Database) -> PeriodicVerify {
    let verify = PeriodicVerify::new(PeriodicVerifyPorts {
        audit: Arc::new(PgAuditLog::new(db)),
        kms: super::kms::kms(config),
        uow: super::postgres::unit_of_work(db),
        progress: Arc::new(PgAuditVerifyProgress::new(db)),
        failures: Arc::new(FailureMetrics::new()),
        clock: Arc::new(SystemClock),
        policy: config.audit_verify_policy(),
    });
    match db.replica() {
        Some(replica) => verify.reading_from(Arc::new(PgAuditLog::on_replica(replica))),
        None => verify,
    }
}

/// Logs a failed run and counts it in [`FAILURES`].
#[derive(Debug)]
struct FailureMetrics;

impl FailureMetrics {
    /// Describes the counter and records every reason at 0, so the series exist (and an alert
    /// on their increase works) before the first failure.
    fn new() -> Self {
        metrics::describe_counter!(FAILURES, "Audit chain verification failures, by reason");
        for reason in FailureReason::ALL {
            metrics::counter!(FAILURES, "reason" => reason.as_str()).increment(0);
        }
        Self
    }
}

impl VerifyFailures for FailureMetrics {
    #[allow(
        clippy::cognitive_complexity,
        reason = "clippy counts expanded tracing macros; SonarSource cognitive complexity is 0"
    )]
    fn failed(&self, tenant: TenantId, broken: &Broken) {
        metrics::counter!(FAILURES, "reason" => broken.reason.as_str()).increment(1);
        tracing::error!(
            tenant = %tenant,
            seq = broken.seq,
            reason = %broken.reason,
            detail = %broken.detail,
            "audit chain verification failed"
        );
    }

    fn unverified(&self, tenant: TenantId, error: &AppError) {
        tracing::warn!(tenant = %tenant, error = %error, "audit chain could not be verified");
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use metrics_exporter_prometheus::PrometheusBuilder;
    use rustdrive_application::fakes::FakeSingletonLock;
    use rustdrive_application::jobs::SingletonRunner;
    use uuid::Uuid;

    use super::*;

    fn unreachable_db() -> Database {
        Database::connect_lazy(&rustdrive_postgres::DbSettings {
            url: "postgres://127.0.0.1:1/unused".into(),
            max_connections: 1,
        })
        .unwrap()
    }

    #[tokio::test]
    async fn the_verifier_replaces_the_placeholder() {
        let mut registry = JobRegistry::default();
        register(&mut registry, &Config::default(), &unreachable_db()).unwrap();
        let task = registry.singletons()[0].clone();
        assert_eq!(task.name(), "audit.verify");
        assert_eq!(task.interval(), Duration::from_mins(15));
        // It reads the database on its tick (the placeholder did nothing).
        let mut runner = SingletonRunner::new(Arc::new(FakeSingletonLock::default()), task);
        assert!(runner.step().await.is_err());
    }

    #[test]
    fn every_reason_is_exposed_at_zero_and_a_failure_counts_its_reason() {
        let recorder = PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, || {
            let failures = FailureMetrics::new();
            let broken = Broken {
                seq: 4,
                reason: FailureReason::Hash,
                detail: "entry hash does not match its content".into(),
            };
            failures.failed(TenantId::from_uuid(Uuid::from_u128(0xA)), &broken);
        });
        let text = handle.render();
        assert!(
            text.contains(r#"rustdrive_audit_verify_failures_total{reason="hash"} 1"#),
            "{text}"
        );
        for reason in ["link", "missing", "checkpoint", "coverage", "other"] {
            let zero = format!(r#"rustdrive_audit_verify_failures_total{{reason="{reason}"}} 0"#);
            assert!(text.contains(&zero), "{text}");
        }
    }
}
