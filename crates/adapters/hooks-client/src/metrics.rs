//! Hook metrics (task 5.6), recorded by the caller of every run through the `metrics` facade
//! and served on `/metrics` by the process's Prometheus recorder:
//!
//! - [`RUNS`]: runs by `trigger` and `outcome`;
//! - [`RUN_DURATION`]: wall-clock seconds per run by `trigger`, protocol included (rendered as
//!   a summary with quantiles, so p95 is read directly);
//! - [`FUEL`]: fuel the hooks role reported, by `trigger`;
//! - [`UNAVAILABLE`]: runs that could not start (no hooks role reachable, refused), by
//!   `trigger`.

use std::time::Duration;

use rustdrive_application::ports::RunReport;
use rustdrive_domain::HookTrigger;

pub const RUNS: &str = "rustdrive_hook_runs_total";
pub const RUN_DURATION: &str = "rustdrive_hook_run_duration_seconds";
pub const FUEL: &str = "rustdrive_hook_fuel_consumed_total";
pub const UNAVAILABLE: &str = "rustdrive_hook_unavailable_total";

/// Describes the metrics to the installed recorder. Call once after installing it.
pub fn describe() {
    metrics::describe_counter!(RUNS, "Upload hook runs by trigger and outcome");
    metrics::describe_histogram!(
        RUN_DURATION,
        metrics::Unit::Seconds,
        "Wall-clock duration of upload hook runs, seen by the caller"
    );
    metrics::describe_counter!(FUEL, "Fuel consumed by upload hook runs");
    metrics::describe_counter!(
        UNAVAILABLE,
        "Upload hook runs that could not start because no hooks role answered"
    );
}

/// Records one finished run.
pub(crate) fn record_run(trigger: HookTrigger, report: &RunReport, elapsed: Duration) {
    let trigger = trigger.as_str();
    metrics::counter!(RUNS, "trigger" => trigger, "outcome" => report.outcome.as_str())
        .increment(1);
    metrics::histogram!(RUN_DURATION, "trigger" => trigger).record(elapsed.as_secs_f64());
    metrics::counter!(FUEL, "trigger" => trigger).increment(report.fuel);
}

/// Records a run that could not start.
pub(crate) fn record_unavailable(trigger: HookTrigger) {
    metrics::counter!(UNAVAILABLE, "trigger" => trigger.as_str()).increment(1);
}
