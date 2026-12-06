//! Dry runs: `POST /v1/hooks/{id}/test` runs pre-commit then post-commit over a sample with
//! an in-memory host and writes only a `hook_runs` row with trigger `test` (decision C19).
//!
//! Each export runs with the limits of its trigger, so a test shows what an upload would see:
//! the post-commit run happens only when the pre-commit run accepted. The sample is at most
//! `upload.simple_max_bytes` (413). Nothing else is written: no node, version, metadata, label
//! or event; one `hook_runs` row per run, without binding, file or version. With no hooks role
//! reachable the test is 503 and writes nothing.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use bytes::Bytes;
use rustdrive_domain::{
    HookComponent, HookComponentId, HookRunId, HookRunRecord, HookTrigger, NodeId, NodeName,
    RunOutcome, VersionId, sanitize_reason,
};

use super::components::{authorize, find};
use super::host::StoredComponent;
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::ports::{FileInfo, HookHost, HookRun, RunReport};
use crate::usecases::Services;

/// The sample a test runs over.
#[derive(Debug, Clone)]
pub struct TestSample {
    /// The file name the hook sees.
    pub name: String,
    pub mime_type: String,
    pub data: Bytes,
}

/// What the runs decided and would write. Reasons are sanitized as uploaders see them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestResult {
    pub pre_commit: RunReport,
    /// Only when the pre-commit run accepted.
    pub post_commit: Option<RunReport>,
}

/// Runs component `id` over `sample`: pre-commit, then post-commit if it accepted.
pub async fn test_component(
    s: &Services,
    ctx: &RequestContext,
    id: HookComponentId,
    sample: TestSample,
) -> Result<TestResult, AppError> {
    authorize(s, ctx, "hooks.test").await?;
    let max = s.settings.simple_upload_max_bytes;
    if sample.data.len() as u64 > max {
        return Err(AppError::new(
            ErrorCode::PayloadTooLarge,
            format!("a test sample is at most {max} bytes"),
        ));
    }
    let name = NodeName::parse(sample.name.as_str())?;
    let mut tx = s.uow.begin().await?;
    let component = find(tx.as_mut(), ctx, id).await?;
    let allowlist = tx.egress_settings().allowlist(ctx.tenant).await?;
    drop(tx);
    let run = HookRun {
        tenant: ctx.tenant,
        component: component.id,
        hook: component.name.clone(),
        sha256: component.sha256.clone(),
        source: Arc::new(StoredComponent {
            uow: s.uow.clone(),
            tenant: ctx.tenant,
            id: component.id,
        }),
        trigger: HookTrigger::PreCommit,
        file: FileInfo {
            node_id: NodeId::from_uuid(s.ids.next()),
            version_id: VersionId::from_uuid(s.ids.next()),
            path: format!("/{}", name.as_str()),
            name: name.as_str().to_owned(),
            mime: sample.mime_type,
            size: sample.data.len() as u64,
        },
        limits: s.settings.hooks.limits(HookTrigger::PreCommit),
        allowlist,
    };
    let result = run_both(s, run, sample.data).await?;
    record(s, ctx, &component, &result).await?;
    Ok(result)
}

/// The pre-commit run, then the post-commit run when the first accepted.
async fn run_both(s: &Services, run: HookRun, data: Bytes) -> Result<TestResult, AppError> {
    let host = SampleHost::new(data, run.limits.max_read_bytes);
    let pre = s.hooks.run(run.clone(), &host).await?;
    let post = if pre.outcome == RunOutcome::Accepted {
        let run = HookRun {
            trigger: HookTrigger::PostCommit,
            limits: s.settings.hooks.limits(HookTrigger::PostCommit),
            ..run
        };
        let host = SampleHost::new(host.data, run.limits.max_read_bytes);
        Some(sanitized(s.hooks.run(run, &host).await?))
    } else {
        None
    };
    Ok(TestResult {
        pre_commit: sanitized(pre),
        post_commit: post,
    })
}

/// Writes one `test` run row per run.
async fn record(
    s: &Services,
    ctx: &RequestContext,
    component: &HookComponent,
    result: &TestResult,
) -> Result<(), AppError> {
    let mut tx = s.uow.begin().await?;
    for report in std::iter::once(&result.pre_commit).chain(&result.post_commit) {
        let row = HookRunRecord {
            id: HookRunId::from_uuid(s.ids.next()),
            tenant: ctx.tenant,
            binding: None,
            component: component.id,
            trigger: HookTrigger::Test,
            node: None,
            version: None,
            outcome: report.outcome,
            reason: report.reason.clone(),
            fuel: report.fuel,
            duration_ms: u64::try_from(report.duration.as_millis()).unwrap_or(u64::MAX),
            error: report.error.clone(),
            at: s.clock.now(),
        };
        tx.hook_runs().insert(&row).await?;
    }
    tx.commit().await
}

/// `report` with its reason as an uploader would see it.
fn sanitized(mut report: RunReport) -> RunReport {
    report.reason = report.reason.as_deref().map(sanitize_reason);
    report
}

/// The [`HookHost`] of a dry run: reads come from the sample, at most `max_read_bytes` over
/// the run; the file has no metadata.
#[derive(Debug)]
struct SampleHost {
    data: Bytes,
    max_read_bytes: u64,
    read: AtomicU64,
}

impl SampleHost {
    fn new(data: Bytes, max_read_bytes: u64) -> Self {
        Self {
            data,
            max_read_bytes,
            read: AtomicU64::new(0),
        }
    }
}

#[async_trait]
impl HookHost for SampleHost {
    async fn read_chunk(&self, offset: u64, len: u32) -> Result<Bytes, String> {
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(self.data.len());
        let end = start.saturating_add(len as usize).min(self.data.len());
        let chunk = self.data.slice(start..end);
        let total = self
            .read
            .fetch_add(chunk.len() as u64, Ordering::Relaxed)
            .saturating_add(chunk.len() as u64);
        if total > self.max_read_bytes {
            return Err(format!("a run reads at most {} bytes", self.max_read_bytes));
        }
        Ok(chunk)
    }

    async fn get_metadata(&self, _namespace: &str) -> Result<Option<String>, String> {
        // A sample is not a stored file, so it has no metadata.
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::hook::GENERIC_REJECTION;

    use super::*;
    use crate::ports::hook_runner::NoHooksRole;
    use crate::usecases::hooks::components::tests::{Fixture, fixture};

    fn elf() -> TestSample {
        TestSample {
            name: "a.out".into(),
            mime_type: "application/x-executable".into(),
            data: Bytes::from_static(b"\x7fELF\x02\x01"),
        }
    }

    /// Nodes, versions and events in the fake database.
    async fn footprint(f: &Fixture) -> (usize, usize, usize) {
        let state = f.world.uow.state().await;
        let versions = state.versions.versions.len();
        (state.tree.nodes.len(), versions, state.events.events.len())
    }

    #[tokio::test]
    async fn a_rejecting_dry_run_shows_the_reason_and_writes_only_its_run_row() {
        let f = fixture().await;
        let scan = f.upload("reject_executables").await;
        f.world
            .hooks
            .reject_with("executables are not allowed\u{7}");
        let before = footprint(&f).await;

        let result = test_component(&f.world.services, &f.admin, scan.id, elf()).await;

        let result = result.unwrap();
        assert_eq!(result.pre_commit.outcome, RunOutcome::Rejected);
        assert_eq!(
            result.pre_commit.reason.as_deref(),
            Some("executables are not allowed"),
            "sanitized as the uploader would see it"
        );
        assert!(
            result.post_commit.is_none(),
            "a rejected file is never committed"
        );
        assert_eq!(footprint(&f).await, before, "no node, version or event");
        let runs = f.world.uow.state().await.hook_runs.runs;
        assert_eq!(runs.len(), 1);
        let run = &runs[0];
        assert_eq!(
            (run.trigger, run.outcome),
            (HookTrigger::Test, RunOutcome::Rejected)
        );
        assert_eq!((run.binding, run.node, run.version), (None, None, None));
        assert_eq!(run.component, scan.id);
        assert_eq!(run.reason.as_deref(), Some("executables are not allowed"));
        let seen = f.world.hooks.runs();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].file.name, "a.out");
        assert_eq!(seen[0].file.path, "/a.out");
        assert_eq!(seen[0].file.size, 6);
        assert_eq!(seen[0].file.mime, "application/x-executable");
    }

    #[tokio::test]
    async fn an_accepting_dry_run_runs_post_commit_too() {
        let f = fixture().await;
        let exif = f.upload("exif_extractor").await;
        let mut done = RunReport::no_op(HookTrigger::PostCommit);
        done.metadata = Some(serde_json::Map::from_iter([("model".into(), "X".into())]));
        done.fuel = 7;
        f.world
            .hooks
            .script(Ok(RunReport::no_op(HookTrigger::PreCommit)));
        f.world.hooks.script(Ok(done.clone()));

        let result = test_component(&f.world.services, &f.admin, exif.id, elf()).await;

        let result = result.unwrap();
        assert_eq!(result.post_commit, Some(done));
        let triggers: Vec<_> = f.world.hooks.runs().iter().map(|r| r.trigger).collect();
        assert_eq!(triggers, [HookTrigger::PreCommit, HookTrigger::PostCommit]);
        let runs = f.world.uow.state().await.hook_runs.runs;
        let outcomes: Vec<_> = runs.iter().map(|r| (r.trigger, r.outcome)).collect();
        assert_eq!(
            outcomes,
            [
                (HookTrigger::Test, RunOutcome::Accepted),
                (HookTrigger::Test, RunOutcome::Completed)
            ]
        );
        assert_eq!(runs[1].fuel, 7);
        assert_eq!(f.world.uow.state().await.metadata.docs.len(), 0);
    }

    #[tokio::test]
    async fn a_failing_dry_run_reports_the_error() {
        let f = fixture().await;
        let scan = f.upload("scan").await;
        let mut trapped = RunReport::ended(RunOutcome::Trapped);
        trapped.error = Some("unreachable executed".into());
        f.world.hooks.script(Ok(trapped));
        let result = test_component(&f.world.services, &f.admin, scan.id, elf()).await;
        let result = result.unwrap();
        assert_eq!(result.pre_commit.outcome, RunOutcome::Trapped);
        assert!(result.post_commit.is_none());
        let runs = f.world.uow.state().await.hook_runs.runs;
        assert_eq!(runs[0].error.as_deref(), Some("unreachable executed"));
        assert_ne!(runs[0].reason.as_deref(), Some(GENERIC_REJECTION));
    }

    #[tokio::test]
    async fn dry_runs_are_refused_without_a_hooks_role_a_component_or_a_small_sample() {
        let f = fixture().await;
        let scan = f.upload("scan").await;
        let mut none = f.world.services.clone();
        none.hooks = Arc::new(NoHooksRole);
        let err = test_component(&none, &f.admin, scan.id, elf()).await;
        assert_eq!(err.unwrap_err().code(), ErrorCode::Unavailable);
        let unknown = HookComponentId::from_uuid(uuid::Uuid::from_u128(5));
        let err = test_component(&f.world.services, &f.admin, unknown, elf()).await;
        assert_eq!(err.unwrap_err().code(), ErrorCode::NotFound);
        let mut small = f.world.services.clone();
        small.settings.simple_upload_max_bytes = 2;
        let err = test_component(&small, &f.admin, scan.id, elf()).await;
        assert_eq!(err.unwrap_err().code(), ErrorCode::PayloadTooLarge);
        let nameless = TestSample {
            name: "a/b".into(),
            ..elf()
        };
        let err = test_component(&f.world.services, &f.admin, scan.id, nameless).await;
        assert_eq!(err.unwrap_err().code(), ErrorCode::InvalidRequest);
        let member = f.scoped_member();
        let err = test_component(&f.world.services, &member, scan.id, elf()).await;
        assert_eq!(err.unwrap_err().code(), ErrorCode::Forbidden);
        assert_eq!(f.world.uow.state().await.hook_runs.runs.len(), 0);
        assert_eq!(f.world.hooks.runs().len(), 0);
    }

    #[tokio::test]
    async fn sample_reads_stop_at_the_end_and_at_the_read_cap() {
        let host = SampleHost::new(Bytes::from_static(b"hello world"), 8);
        assert_eq!(host.read_chunk(0, 5).await.unwrap(), "hello");
        assert_eq!(host.read_chunk(50, 10).await.unwrap(), "");
        assert!(
            host.read_chunk(6, 5).await.is_err(),
            "10 bytes > the cap of 8"
        );
        assert_eq!(host.get_metadata("hook.x").await.unwrap(), None);
    }
}
