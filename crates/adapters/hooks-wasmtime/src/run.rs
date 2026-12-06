//! One run: a fresh `Store` with the run's fuel, memory limiter and deadline, an instance of
//! the compiled component, and the call of the trigger's export. Whatever happens, the run ends
//! with a report (decision C15's outcomes).
//!
//! A `test` run calls `pre-commit` and, unless it rejects, `post-commit` on the same instance:
//! the report shows what the hook would decide and write on both triggers.

use std::time::{Duration, Instant};

use rustdrive_hooks_protocol::{WireFile, WireLimits, WireOutcome, WireReport, WireTrigger};
use wasmtime::{Engine, Store, Trap};

use crate::bindings::UploadHook;
use crate::bindings::rustdrive::hooks::types::{FileInfo, Verdict};
use crate::host::{CallerLost, RunState};
use crate::limits::{DeadlineExceeded, MemoryLimitExceeded, on_epoch};
use crate::link::BoxLink;
use crate::validate::{HookPre, cut};

/// Longest reason or error in a report: the caller cuts reasons to 1 KiB, the rest only bounds
/// the frame.
pub const MAX_REPORT_TEXT_BYTES: usize = 4 * 1024;

/// How long past its deadline a run may take to stop. The epoch callback and the host calls'
/// timeouts stop it at the deadline; this only bounds the unexpected.
const GRACE: Duration = Duration::from_secs(1);

/// What to run.
#[derive(Debug, Clone)]
pub struct RunInput {
    pub trigger: WireTrigger,
    pub file: WireFile,
    pub limits: WireLimits,
}

/// How the component's export answered.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Ended {
    outcome: WireOutcome,
    reason: Option<String>,
}

impl Ended {
    fn new(outcome: WireOutcome, reason: Option<String>) -> Self {
        Self { outcome, reason }
    }
}

/// Runs `pre` once over `link`; returns the report and the link, for `Done`.
pub async fn execute(
    engine: &Engine,
    pre: &HookPre,
    link: BoxLink,
    input: RunInput,
) -> (WireReport, BoxLink) {
    let started = Instant::now();
    let deadline = started + Duration::from_millis(input.limits.budget_ms);
    let mut store = Store::new(engine, RunState::new(link, &input.limits, deadline));
    store.limiter(|state| &mut state.limiter);
    store.set_epoch_deadline(1);
    store.epoch_deadline_callback(on_epoch(deadline));
    let file = file_info(input.file);
    let ended = match store.set_fuel(input.limits.fuel) {
        Ok(()) => {
            let call = call(pre, &mut store, input.trigger, &file);
            let stop = tokio::time::Instant::from_std(deadline + GRACE);
            tokio::time::timeout_at(stop, call)
                .await
                .unwrap_or_else(|_| Err(DeadlineExceeded.into()))
        }
        Err(err) => Err(err),
    };
    let fuel = input
        .limits
        .fuel
        .saturating_sub(store.get_fuel().unwrap_or(0));
    let state = store.into_data();
    let logs = state
        .logs
        .lock()
        .map(|mut logs| std::mem::take(&mut *logs).finish())
        .unwrap_or_default();
    let mut report = report(ended);
    report.metadata = state.writes.metadata;
    report.labels = state.writes.labels;
    report.annotations = state.writes.annotations;
    report.logs = logs;
    report.fuel = fuel;
    report.duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    (report, state.link)
}

async fn call(
    pre: &HookPre,
    store: &mut Store<RunState>,
    trigger: WireTrigger,
    file: &FileInfo,
) -> wasmtime::Result<Ended> {
    let hook = pre.instantiate_async(&mut *store).await?;
    match trigger {
        WireTrigger::PreCommit => pre_commit(&hook, store, file).await,
        WireTrigger::PostCommit => post_commit(&hook, store, file).await,
        WireTrigger::Test => {
            let verdict = pre_commit(&hook, store, file).await?;
            if verdict.outcome == WireOutcome::Rejected {
                return Ok(verdict);
            }
            let processed = post_commit(&hook, store, file).await?;
            Ok(match processed.outcome {
                WireOutcome::Failed => processed,
                _ => verdict,
            })
        }
    }
}

async fn pre_commit(
    hook: &UploadHook,
    store: &mut Store<RunState>,
    file: &FileInfo,
) -> wasmtime::Result<Ended> {
    Ok(match hook.call_pre_commit(&mut *store, file).await? {
        Verdict::Accept => Ended::new(WireOutcome::Accepted, None),
        Verdict::Reject(reason) => Ended::new(WireOutcome::Rejected, Some(reason)),
    })
}

async fn post_commit(
    hook: &UploadHook,
    store: &mut Store<RunState>,
    file: &FileInfo,
) -> wasmtime::Result<Ended> {
    Ok(match hook.call_post_commit(&mut *store, file).await? {
        Ok(()) => Ended::new(WireOutcome::Completed, None),
        Err(reason) => Ended::new(WireOutcome::Failed, Some(reason)),
    })
}

/// The report of a run that ended as `ended`, before its writes, logs and usage are added.
fn report(ended: wasmtime::Result<Ended>) -> WireReport {
    match ended {
        Ok(Ended { outcome, reason }) => WireReport {
            reason: reason.map(|r| cut(r, MAX_REPORT_TEXT_BYTES)),
            ..WireReport::ended(outcome)
        },
        Err(err) => WireReport {
            error: Some(cut(format!("{err:#}"), MAX_REPORT_TEXT_BYTES)),
            ..WireReport::ended(classify(&err))
        },
    }
}

/// The outcome of a run that ended with `err`.
pub fn classify(err: &wasmtime::Error) -> WireOutcome {
    if err.is::<DeadlineExceeded>() {
        WireOutcome::Timeout
    } else if err.is::<MemoryLimitExceeded>()
        || matches!(err.downcast_ref::<Trap>(), Some(Trap::OutOfFuel))
    {
        WireOutcome::LimitExceeded
    } else if err.is::<CallerLost>() {
        WireOutcome::Crashed
    } else {
        WireOutcome::Trapped
    }
}

fn file_info(file: WireFile) -> FileInfo {
    FileInfo {
        node_id: file.node_id,
        version_id: file.version_id,
        name: file.name,
        mime: file.mime,
        size: file.size,
        path: file.path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_map_to_outcomes() {
        let cases: [(wasmtime::Error, WireOutcome); 5] = [
            (DeadlineExceeded.into(), WireOutcome::Timeout),
            (
                MemoryLimitExceeded { limit: 1 }.into(),
                WireOutcome::LimitExceeded,
            ),
            (Trap::OutOfFuel.into(), WireOutcome::LimitExceeded),
            (CallerLost("gone".into()).into(), WireOutcome::Crashed),
            (Trap::UnreachableCodeReached.into(), WireOutcome::Trapped),
        ];
        for (err, outcome) in cases {
            assert_eq!(classify(&err), outcome, "{err}");
        }
    }

    #[test]
    fn a_report_keeps_the_reason_or_the_error_bounded() {
        let rejected = report(Ok(Ended::new(
            WireOutcome::Rejected,
            Some("r".repeat(10_000)),
        )));
        assert_eq!(rejected.outcome, WireOutcome::Rejected);
        assert_eq!(rejected.reason.unwrap().len(), MAX_REPORT_TEXT_BYTES);
        let timeout = report(Err(DeadlineExceeded.into()));
        assert_eq!(timeout.outcome, WireOutcome::Timeout);
        assert!(timeout.error.unwrap().contains("time budget"));
    }
}
