use std::collections::VecDeque;
use std::sync::Mutex;

use async_trait::async_trait;
use rustdrive_domain::{HookName, HookTrigger, TenantId};

use crate::error::AppError;
use crate::ports::HookRunner;
use crate::ports::hook_runner::{
    ComponentInfo, FileInfo, HookHost, HookRun, RunReport, supported_component,
};

/// A run [`FakeHooks`] received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRun {
    pub tenant: TenantId,
    pub hook: HookName,
    pub trigger: HookTrigger,
    pub file: FileInfo,
}

/// Scripted per run: each run takes the next scripted report, else the standing one
/// ([`FakeHooks::reject_with`]), else decides nothing. Validation accepts unless told
/// otherwise. Records every run.
#[derive(Debug, Default)]
pub struct FakeHooks {
    script: Mutex<VecDeque<Result<RunReport, AppError>>>,
    reject: Mutex<Option<String>>,
    invalid: Mutex<Option<String>>,
    seen: Mutex<Vec<RecordedRun>>,
}

impl FakeHooks {
    /// Every pre-commit run without a scripted report rejects with `reason`.
    pub fn reject_with(&self, reason: &str) {
        *lock(&self.reject) = Some(reason.to_owned());
    }

    /// The next run answers `report` (or fails with the error).
    pub fn script(&self, report: Result<RunReport, AppError>) {
        lock(&self.script).push_back(report);
    }

    /// Validation fails with 422 `invalid_component` naming `mismatch`.
    pub fn invalid_with(&self, mismatch: &str) {
        *lock(&self.invalid) = Some(mismatch.to_owned());
    }

    /// Every run so far, in order.
    pub fn runs(&self) -> Vec<RecordedRun> {
        lock(&self.seen).clone()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[async_trait]
impl HookRunner for FakeHooks {
    async fn validate(&self, _wasm: &[u8]) -> Result<ComponentInfo, AppError> {
        match lock(&self.invalid).clone() {
            Some(mismatch) => Err(AppError::invalid_component(mismatch)),
            None => Ok(supported_component()),
        }
    }

    async fn run(&self, run: HookRun, _host: &dyn HookHost) -> Result<RunReport, AppError> {
        lock(&self.seen).push(RecordedRun {
            tenant: run.tenant,
            hook: run.hook.clone(),
            trigger: run.trigger,
            file: run.file.clone(),
        });
        if let Some(scripted) = lock(&self.script).pop_front() {
            return scripted;
        }
        let reject = lock(&self.reject).clone();
        Ok(match reject {
            Some(reason) if run.trigger == HookTrigger::PreCommit => RunReport::rejected(reason),
            _ => RunReport::no_op(run.trigger),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use bytes::Bytes;
    use rustdrive_domain::{EgressAllowlist, HookComponentId, NodeId, RunOutcome, VersionId};
    use uuid::Uuid;

    use super::*;
    use crate::error::{ErrorCode, ProblemExtra};
    use crate::ports::hook_runner::{ComponentSource, HookLimits};

    #[derive(Debug)]
    struct NoBytes;

    #[async_trait]
    impl ComponentSource for NoBytes {
        async fn wasm(&self) -> Result<Bytes, AppError> {
            Ok(Bytes::new())
        }
    }

    struct NoHost;

    #[async_trait]
    impl HookHost for NoHost {
        async fn read_chunk(&self, _: u64, _: u32) -> Result<Bytes, String> {
            Ok(Bytes::new())
        }
        async fn get_metadata(&self, _: &str) -> Result<Option<String>, String> {
            Ok(None)
        }
    }

    fn run(trigger: HookTrigger) -> HookRun {
        HookRun {
            tenant: TenantId::from_uuid(Uuid::from_u128(1)),
            component: HookComponentId::from_uuid(Uuid::from_u128(2)),
            hook: HookName::parse("reject_executables").unwrap(),
            sha256: "0".repeat(64),
            source: Arc::new(NoBytes),
            trigger,
            file: FileInfo {
                node_id: NodeId::from_uuid(Uuid::from_u128(3)),
                version_id: VersionId::from_uuid(Uuid::from_u128(4)),
                name: "a.exe".into(),
                mime: "application/x-msdownload".into(),
                size: 2,
                path: "/a.exe".into(),
            },
            limits: HookLimits {
                fuel: 1,
                memory_bytes: 1,
                budget: Duration::from_secs(2),
                max_read_bytes: 1,
            },
            allowlist: EgressAllowlist::any(),
        }
    }

    #[tokio::test]
    async fn runs_follow_the_script_then_the_standing_answer() {
        let hooks = FakeHooks::default();
        let first = hooks
            .run(run(HookTrigger::PreCommit), &NoHost)
            .await
            .unwrap();
        assert_eq!(first.outcome, RunOutcome::Accepted);
        hooks.script(Ok(RunReport::ended(RunOutcome::Timeout)));
        hooks.reject_with("no executables");
        let scripted = hooks.run(run(HookTrigger::PreCommit), &NoHost).await;
        assert_eq!(scripted.unwrap().outcome, RunOutcome::Timeout);
        let standing = hooks.run(run(HookTrigger::PreCommit), &NoHost).await;
        assert_eq!(standing.unwrap().reason.as_deref(), Some("no executables"));
        let post = hooks.run(run(HookTrigger::PostCommit), &NoHost).await;
        assert_eq!(
            post.unwrap().outcome,
            RunOutcome::Completed,
            "rejecting is pre-commit only"
        );
        let runs = hooks.runs();
        assert_eq!(runs.len(), 4);
        assert_eq!(runs[0].file.name, "a.exe");
    }

    #[tokio::test]
    async fn validation_can_be_made_to_fail_with_the_mismatch() {
        let hooks = FakeHooks::default();
        assert_eq!(hooks.validate(b"").await.unwrap(), supported_component());
        hooks.invalid_with("missing export pre-commit");
        let err = hooks.validate(b"").await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidComponent);
        assert_eq!(
            err.extra(),
            Some(&ProblemExtra::Mismatch("missing export pre-commit".into()))
        );
    }
}
