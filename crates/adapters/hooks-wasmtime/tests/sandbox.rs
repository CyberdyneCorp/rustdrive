//! The hooks role against real components (tasks 4.1–4.3): validation, the per-run limits and
//! their outcomes, the compiled cache, and every host function. The components are the crates
//! under `tests/fixtures/`, built by `scripts/build_hooks.sh` into `RUSTDRIVE_HOOK_FIXTURES`;
//! without it these tests skip, with it a missing fixture fails.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod common;

use std::time::{Duration, Instant};

use bytes::Bytes;
use common::{Run, Script, fixture, run, runtime, validate};
use rustdrive_hooks_protocol::{FetchResult, WireLimits, WireOutcome, WireTrigger};
use rustdrive_hooks_wasmtime::logs::{MAX_LOG_BYTES, TRUNCATED, line_cost};
use serde_json::{Value, json};

// --- 4.1 validation ---------------------------------------------------------------------

#[tokio::test]
async fn a_component_of_the_upload_hook_world_is_valid() {
    let Some(probe) = fixture("probe") else {
        return;
    };
    let runtime = runtime();
    let valid = validate(&runtime, &probe).await.unwrap();
    assert_eq!(valid, ("upload-hook".into(), "0.1.0".into()));
}

#[tokio::test]
async fn a_component_of_another_world_is_invalid_and_names_the_mismatch() {
    let Some(wrong) = fixture("wrong-world") else {
        return;
    };
    let mismatch = validate(&runtime(), &wrong).await.unwrap_err();
    assert!(
        mismatch.contains("pre-commit") || mismatch.contains("post-commit"),
        "{mismatch}"
    );
}

#[tokio::test]
async fn a_component_importing_sockets_is_invalid() {
    let Some(sockets) = fixture("socket-import") else {
        return;
    };
    let runtime = runtime();
    let mismatch = validate(&runtime, &sockets).await.unwrap_err();
    assert!(mismatch.contains("wasi:sockets/tcp"), "{mismatch}");
    assert!(mismatch.contains("may not use"), "{mismatch}");
    assert_eq!(
        runtime.cached_count(),
        0,
        "an invalid component is not cached"
    );
}

#[tokio::test]
async fn bytes_that_are_not_a_component_are_invalid() {
    if fixture("probe").is_none() {
        return;
    }
    let garbage = Bytes::from_static(b"\0asm but not really");
    let mismatch = validate(&runtime(), &garbage).await.unwrap_err();
    assert!(
        mismatch.contains("not a WebAssembly component"),
        "{mismatch}"
    );
}

// --- 4.2 runs, limits and the cache -----------------------------------------------------

#[tokio::test]
async fn an_accepting_run_reports_its_logs_fuel_and_duration() {
    let Some(probe) = fixture("probe") else {
        return;
    };
    let seen = run(
        &runtime(),
        Run::pre_commit(&probe, "accept"),
        &Script::default(),
    )
    .await;
    let report = seen.report();
    assert_eq!(report.outcome, WireOutcome::Accepted, "{report:?}");
    let lines: Vec<&str> = report.logs.iter().map(|l| l.message.as_str()).collect();
    assert_eq!(lines, ["hello from the probe", "to stdout", "to stderr"]);
    assert!(report.fuel > 0);
    assert!(report.error.is_none() && report.reason.is_none());
}

#[tokio::test]
async fn a_rejection_carries_its_reason() {
    let Some(probe) = fixture("probe") else {
        return;
    };
    let runtime = runtime();
    let seen = run(
        &runtime,
        Run::pre_commit(&probe, "reject"),
        &Script::default(),
    )
    .await;
    assert_eq!(seen.report().outcome, WireOutcome::Rejected);
    assert_eq!(seen.report().reason.as_deref(), Some("no thanks"));
    let post = Run {
        trigger: WireTrigger::PostCommit,
        ..Run::pre_commit(&probe, "reject")
    };
    let seen = run(&runtime, post, &Script::default()).await;
    assert_eq!(seen.report().outcome, WireOutcome::Failed);
    assert_eq!(seen.report().reason.as_deref(), Some("no thanks"));
}

#[tokio::test]
async fn running_out_of_fuel_is_limit_exceeded() {
    let Some(probe) = fixture("probe") else {
        return;
    };
    let started = Instant::now();
    let spin = Run {
        limits: WireLimits {
            fuel: 50_000_000,
            budget_ms: 30_000,
            ..common::pre_commit_limits()
        },
        ..Run::pre_commit(&probe, "spin")
    };
    let seen = run(&runtime(), spin, &Script::default()).await;
    let report = seen.report();
    assert_eq!(report.outcome, WireOutcome::LimitExceeded, "{report:?}");
    assert_eq!(report.fuel, 50_000_000);
    assert!(started.elapsed() < Duration::from_secs(20));
}

#[tokio::test]
async fn a_busy_component_is_interrupted_at_its_budget() {
    let Some(probe) = fixture("probe") else {
        return;
    };
    // A loop of clock reads uses little fuel: the 2 s epoch deadline stops it.
    let seen = run(
        &runtime(),
        Run::pre_commit(&probe, "slow"),
        &Script::default(),
    )
    .await;
    let report = seen.report();
    assert_eq!(report.outcome, WireOutcome::Timeout, "{report:?}");
    assert!(report.duration_ms >= 2000, "{report:?}");
    // The budget, the run's 1 s grace and 1 s of slack for a loaded runner.
    assert!(report.duration_ms < 4000, "{report:?}");
    assert!(report.error.as_deref().unwrap().contains("time budget"));
}

#[tokio::test]
async fn growing_past_the_memory_limit_is_limit_exceeded() {
    let Some(probe) = fixture("probe") else {
        return;
    };
    // The caller asks for more than the role's ceiling of 64 MiB; the ceiling applies.
    let grow = Run {
        limits: WireLimits {
            memory_bytes: u64::MAX,
            ..common::pre_commit_limits()
        },
        ..Run::pre_commit(&probe, "grow")
    };
    let seen = run(&runtime(), grow, &Script::default()).await;
    let report = seen.report();
    assert_eq!(report.outcome, WireOutcome::LimitExceeded, "{report:?}");
    assert!(
        report
            .error
            .as_deref()
            .unwrap()
            .contains("memory limit of 67108864"),
        "{report:?}"
    );
}

#[tokio::test]
async fn a_trap_is_trapped() {
    let Some(probe) = fixture("probe") else {
        return;
    };
    let seen = run(
        &runtime(),
        Run::pre_commit(&probe, "trap"),
        &Script::default(),
    )
    .await;
    let report = seen.report();
    assert_eq!(report.outcome, WireOutcome::Trapped, "{report:?}");
    assert!(report.error.is_some());
}

#[tokio::test]
async fn compiled_components_are_cached_by_sha256() {
    let Some(probe) = fixture("probe") else {
        return;
    };
    let runtime = runtime();
    let first = run(
        &runtime,
        Run::pre_commit(&probe, "accept"),
        &Script::default(),
    )
    .await;
    assert!(first.needed_component);
    let second = run(
        &runtime,
        Run::pre_commit(&probe, "accept"),
        &Script::default(),
    )
    .await;
    assert!(!second.needed_component, "the second run hits the cache");
    assert_eq!(second.report().outcome, WireOutcome::Accepted);
    assert_eq!(runtime.cached_count(), 1);

    // Validation caches too, so a component's first run needs no upload.
    let fresh = common::runtime();
    validate(&fresh, &probe).await.unwrap();
    let after = run(
        &fresh,
        Run::pre_commit(&probe, "accept"),
        &Script::default(),
    )
    .await;
    assert!(!after.needed_component);
}

#[tokio::test]
async fn bytes_that_do_not_match_the_sha256_are_refused() {
    let Some(probe) = fixture("probe") else {
        return;
    };
    let runtime = runtime();
    let forged = Run {
        upload: Some(Bytes::from_static(b"other bytes")),
        ..Run::pre_commit(&probe, "accept")
    };
    let seen = run(&runtime, forged, &Script::default()).await;
    assert_eq!(
        seen.refused.as_deref(),
        Some("the component does not match its sha256")
    );
    assert_eq!(runtime.cached_count(), 0);
}

#[tokio::test]
async fn a_test_run_calls_both_exports() {
    let Some(probe) = fixture("probe") else {
        return;
    };
    let runtime = runtime();
    let test = |name| Run {
        trigger: WireTrigger::Test,
        ..Run::pre_commit(&probe, name)
    };
    let seen = run(&runtime, test("write"), &Script::default()).await;
    let report = seen.report();
    assert_eq!(report.outcome, WireOutcome::Accepted, "{report:?}");
    assert_eq!(
        report.labels,
        ["invoice"],
        "the repeat in post-commit is ignored"
    );
    assert_eq!(report.annotations.len(), 2, "one from each export");
    let seen = run(&runtime, test("reject"), &Script::default()).await;
    assert_eq!(seen.report().outcome, WireOutcome::Rejected);
}

// --- 4.3 host functions -----------------------------------------------------------------

#[tokio::test]
async fn reads_stop_at_the_runs_read_cap() {
    let Some(probe) = fixture("probe") else {
        return;
    };
    let runtime = runtime();
    let content = Bytes::from(vec![7u8; 300 * 1024]);
    let script = Script {
        content: content.clone(),
        ..Script::default()
    };
    let capped = Run {
        limits: WireLimits {
            max_read_bytes: 100 * 1024,
            ..common::pre_commit_limits()
        },
        ..Run::pre_commit(&probe, "read-all")
    };
    let seen = run(&runtime, capped, &script).await;
    let report = seen.report();
    assert_eq!(report.outcome, WireOutcome::Rejected, "{report:?}");
    let reason = report.reason.as_deref().unwrap();
    assert!(reason.contains("read limit of 102400 bytes"), "{reason}");
    assert_eq!(
        seen.read_asked,
        100 * 1024,
        "never more than the cap is asked"
    );

    let whole = run(&runtime, Run::pre_commit(&probe, "read-all"), &script).await;
    assert_eq!(whole.report().outcome, WireOutcome::Accepted);
    // Five reads reach the end (the fifth is short), the sixth finds nothing.
    assert_eq!(whole.read_asked, 6 * 64 * 1024);
}

#[tokio::test]
async fn writes_come_back_in_the_report() {
    let Some(probe) = fixture("probe") else {
        return;
    };
    let post = Run {
        trigger: WireTrigger::PostCommit,
        ..Run::pre_commit(&probe, "write")
    };
    let seen = run(&runtime(), post, &Script::default()).await;
    let report = seen.report();
    assert_eq!(report.outcome, WireOutcome::Completed, "{report:?}");
    assert_eq!(
        report.metadata.clone().map(Value::Object),
        Some(json!({"pages": 3}))
    );
    assert_eq!(report.labels, ["invoice"]);
    assert_eq!(report.annotations[0].anchor, json!({"page": 1}));
    assert_eq!(report.annotations[0].body, json!({"text": "total"}));
}

#[tokio::test]
async fn a_write_to_a_foreign_namespace_is_refused() {
    let Some(probe) = fixture("probe") else {
        return;
    };
    let seen = run(
        &runtime(),
        Run::pre_commit(&probe, "foreign"),
        &Script::default(),
    )
    .await;
    let report = seen.report();
    assert_eq!(report.outcome, WireOutcome::Rejected, "{report:?}");
    let reason = report.reason.as_deref().unwrap();
    assert!(reason.contains("only its own namespace"), "{reason}");
    assert!(reason.contains("system.labels"), "{reason}");
    assert!(report.metadata.is_none(), "nothing is written");
}

#[tokio::test]
async fn get_metadata_asks_the_caller() {
    let Some(probe) = fixture("probe") else {
        return;
    };
    let script = Script {
        metadata: Some(r#"{"seen":true}"#.into()),
        ..Script::default()
    };
    let seen = run(&runtime(), Run::pre_commit(&probe, "metadata"), &script).await;
    assert_eq!(seen.metadata_asked, ["hook.probe"]);
    assert_eq!(seen.report().reason.as_deref(), Some(r#"{"seen":true}"#));
}

#[tokio::test]
async fn a_fetch_of_the_metadata_address_is_refused_by_the_caller() {
    let Some(probe) = fixture("probe") else {
        return;
    };
    // The hooks role has no socket: the fetch goes to the caller, whose egress guard refuses
    // it before any connection, and the component sees only the class.
    let seen = run(
        &runtime(),
        Run::pre_commit(&probe, "fetch"),
        &Script::default(),
    )
    .await;
    assert_eq!(seen.fetches.len(), 1);
    assert_eq!(
        seen.fetches[0].url,
        "http://169.254.169.254/latest/meta-data"
    );
    assert_eq!(seen.fetches[0].method, "GET");
    let report = seen.report();
    assert_eq!(report.outcome, WireOutcome::Rejected, "{report:?}");
    assert_eq!(report.reason.as_deref(), Some("private_address"));
}

#[tokio::test]
async fn a_fetched_response_reaches_the_component() {
    let Some(probe) = fixture("probe") else {
        return;
    };
    let script = Script {
        fetch: FetchResult::Response {
            status: 204,
            headers: Vec::new(),
            body: Bytes::new(),
        },
        ..Script::default()
    };
    let seen = run(&runtime(), Run::pre_commit(&probe, "fetch"), &script).await;
    assert_eq!(seen.report().reason.as_deref(), Some("fetched 204"));
}

#[tokio::test]
async fn logs_are_capped_per_run() {
    let Some(probe) = fixture("probe") else {
        return;
    };
    let seen = run(
        &runtime(),
        Run::pre_commit(&probe, "log-flood"),
        &Script::default(),
    )
    .await;
    let report = seen.report();
    assert_eq!(report.outcome, WireOutcome::Accepted, "{report:?}");
    let bytes: usize = report.logs.iter().map(|l| l.message.len()).sum();
    assert!(bytes <= MAX_LOG_BYTES + TRUNCATED.len(), "{bytes}");
    assert_eq!(report.logs.last().unwrap().message, TRUNCATED);
}

#[tokio::test]
async fn a_flood_of_empty_lines_is_capped_and_the_report_arrives() {
    let Some(probe) = fixture("probe") else {
        return;
    };
    let seen = run(
        &runtime(),
        Run::pre_commit(&probe, "empty-flood"),
        &Script::default(),
    )
    .await;
    let report = seen.report();
    assert_eq!(report.outcome, WireOutcome::Accepted, "{report:?}");
    assert_eq!(report.logs.len(), MAX_LOG_BYTES / line_cost("") + 1);
    assert_eq!(report.logs.last().unwrap().message, TRUNCATED);
}

#[tokio::test]
async fn a_run_waiting_on_a_silent_caller_ends_at_its_budget() {
    let Some(probe) = fixture("probe") else {
        return;
    };
    let script = Script {
        silent: true,
        ..Script::default()
    };
    let short = Run {
        limits: WireLimits {
            budget_ms: 500,
            ..common::pre_commit_limits()
        },
        ..Run::pre_commit(&probe, "read-once")
    };
    let seen = run(&runtime(), short, &script).await;
    let report = seen.report();
    assert_eq!(report.outcome, WireOutcome::Timeout, "{report:?}");
    assert!(report.duration_ms >= 500, "{report:?}");
    // The budget, the run's 1 s grace and 1 s of slack for a loaded runner.
    assert!(report.duration_ms < 2500, "{report:?}");
}

#[tokio::test]
async fn a_caller_vanishing_mid_run_leaves_the_role_serving() {
    let Some(probe) = fixture("probe") else {
        return;
    };
    let runtime = runtime();
    let script = Script {
        vanish: true,
        ..Script::default()
    };
    let seen = run(&runtime, Run::pre_commit(&probe, "read-once"), &script).await;
    assert!(seen.report.is_none());
    let next = run(
        &runtime,
        Run::pre_commit(&probe, "accept"),
        &Script::default(),
    )
    .await;
    assert_eq!(next.report().outcome, WireOutcome::Accepted);
}
