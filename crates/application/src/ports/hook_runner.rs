//! Runs tenant WebAssembly upload hooks (phase 5, decision C16).
//!
//! The production adapter (`rustdrive-hooks-client`, W2-HOOK-PIPELINE) speaks the
//! `rustdrive-hooks-protocol` to the `hooks` role, which owns the sandbox; API nodes never
//! parse untrusted WebAssembly, validation included. During a run the hooks role calls back
//! into the caller: [`HookHost`] serves `read-chunk` and `get-metadata` (implemented by the use
//! case), and the client adapter serves `http-fetch` through its own `EgressClient` with the
//! run's allowlist. Writes (`set-metadata`, `add-label`, `add-annotation`) come back in the
//! [`RunReport`]; the hooks role never writes anything.
//!
//! [`NoHooksRole`] is the adapter when no hooks role is configured: validation and every run
//! are 503, so `POST /v1/hooks` answers 503 and a bound pre-commit hook fails closed (unless
//! its binding fails open). Uploads without bindings never call the runner.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use rustdrive_domain::hook::{WIT_VERSION, WIT_WORLD};
use rustdrive_domain::{
    EgressAllowlist, HookComponentId, HookName, HookTrigger, NodeId, RunOutcome, TenantId,
    VersionId,
};
use serde_json::{Map, Value};

use crate::error::AppError;

/// What validation learned about a component.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentInfo {
    /// The world it implements (`upload-hook`).
    pub world: String,
    /// The `rustdrive:hooks` version it targets (`0.1.0`).
    pub wit_version: String,
}

/// The limits of one run (`hooks.*` settings).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookLimits {
    pub fuel: u64,
    pub memory_bytes: u64,
    /// The epoch deadline: `hooks.pre_commit_budget_ms` or `hooks.post_commit_budget_ms`.
    pub budget: Duration,
    /// Most decrypted bytes `read-chunk` returns over the run, enforced by caller and worker.
    pub max_read_bytes: u64,
}

/// The WIT `file-info` record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileInfo {
    /// The file; for a new file, the ID pre-allocated for it.
    pub node_id: NodeId,
    /// The version; pre-allocated for a pre-commit run.
    pub version_id: VersionId,
    pub name: String,
    pub mime: String,
    pub size: u64,
    /// The file's path from its drive root, `/`-separated.
    pub path: String,
}

/// Where the component's bytes come from when the hooks role does not have them cached
/// (`NeedComponent`).
#[async_trait]
pub trait ComponentSource: Send + Sync + fmt::Debug {
    async fn wasm(&self) -> Result<Bytes, AppError>;
}

/// One run to perform.
#[derive(Debug, Clone)]
pub struct HookRun {
    pub tenant: TenantId,
    pub component: HookComponentId,
    /// The component's name: the run may write only namespace `hook.<name>`.
    pub hook: HookName,
    /// Lower-case hex SHA-256 of the bytes, the hooks role's cache key.
    pub sha256: String,
    pub source: Arc<dyn ComponentSource>,
    pub trigger: HookTrigger,
    pub file: FileInfo,
    pub limits: HookLimits,
    /// The tenant's egress allowlist, applied to `http-fetch`.
    pub allowlist: EgressAllowlist,
}

/// The host calls the use case serves during a run. An `Err` is returned to the component as
/// the call's error string; it never fails the run by itself.
#[async_trait]
pub trait HookHost: Send + Sync {
    /// Up to `len` decrypted bytes of the file from `offset`; fewer at the end, none past it.
    async fn read_chunk(&self, offset: u64, len: u32) -> Result<Bytes, String>;

    /// The file's metadata document in `namespace`, as JSON text.
    async fn get_metadata(&self, namespace: &str) -> Result<Option<String>, String>;
}

/// An annotation a hook asks to add, anchored to the run's version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotationWrite {
    pub anchor: Value,
    pub body: Value,
}

/// One line the component logged (WIT `log`, or WASI stdout/stderr at level 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    pub level: u8,
    pub message: String,
}

/// How a run ended and what it asks to write. Only `accepted` and `completed` runs' writes
/// are applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunReport {
    pub outcome: RunOutcome,
    /// A rejection's reason (unsanitized) or the error the component returned.
    pub reason: Option<String>,
    /// The `set-metadata` document for `hook.<name>`; the last call wins.
    pub metadata: Option<Map<String, Value>>,
    /// `add-label` names, in call order.
    pub labels: Vec<String>,
    pub annotations: Vec<AnnotationWrite>,
    /// Capped at 64 KiB per run.
    pub logs: Vec<LogLine>,
    pub fuel: u64,
    pub duration: Duration,
    /// Trap, limit or crash details for admins; never shown to uploaders.
    pub error: Option<String>,
}

impl RunReport {
    /// A run that ended with `outcome` and wrote nothing.
    pub fn ended(outcome: RunOutcome) -> Self {
        Self {
            outcome,
            reason: None,
            metadata: None,
            labels: Vec::new(),
            annotations: Vec::new(),
            logs: Vec::new(),
            fuel: 0,
            duration: Duration::ZERO,
            error: None,
        }
    }

    /// The decision of a hook that does nothing: `accepted` before the commit, `completed`
    /// after it.
    pub fn no_op(trigger: HookTrigger) -> Self {
        Self::ended(match trigger {
            HookTrigger::PreCommit | HookTrigger::Test => RunOutcome::Accepted,
            HookTrigger::PostCommit => RunOutcome::Completed,
        })
    }

    /// A pre-commit rejection with `reason`.
    pub fn rejected(reason: impl Into<String>) -> Self {
        Self {
            reason: Some(reason.into()),
            ..Self::ended(RunOutcome::Rejected)
        }
    }
}

#[async_trait]
pub trait HookRunner: Send + Sync + fmt::Debug {
    /// Checks that `wasm` is a component implementing a supported `rustdrive:hooks` world.
    /// Fails with 422 `invalid_component` naming the mismatch, or 503 `unavailable` when no
    /// hooks role is reachable.
    async fn validate(&self, wasm: &[u8]) -> Result<ComponentInfo, AppError>;

    /// Runs `run` in the sandbox. A run that goes wrong (trap, limit, timeout, a dropped
    /// connection: `crashed`) is an `Ok` report; `Err` only when no run could start (503).
    async fn run(&self, run: HookRun, host: &dyn HookHost) -> Result<RunReport, AppError>;
}

/// The adapter without a hooks role: validation and runs are 503. No run is possible, so the
/// answer is undetermined and never an acceptance: the caller fails closed unless the binding
/// fails open.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoHooksRole;

const NO_HOOKS_ROLE: &str = "no hooks role is configured; set hooks.endpoint";

#[async_trait]
impl HookRunner for NoHooksRole {
    async fn validate(&self, _wasm: &[u8]) -> Result<ComponentInfo, AppError> {
        Err(AppError::unavailable(NO_HOOKS_ROLE))
    }

    async fn run(&self, _run: HookRun, _host: &dyn HookHost) -> Result<RunReport, AppError> {
        Err(AppError::unavailable(NO_HOOKS_ROLE))
    }
}

/// What a valid component of this build reports.
pub fn supported_component() -> ComponentInfo {
    ComponentInfo {
        world: WIT_WORLD.to_owned(),
        wit_version: WIT_VERSION.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;

    #[test]
    fn no_op_reports_decide_nothing() {
        let pre = RunReport::no_op(HookTrigger::PreCommit);
        assert_eq!(pre.outcome, RunOutcome::Accepted);
        assert!(pre.metadata.is_none() && pre.labels.is_empty());
        assert_eq!(
            RunReport::no_op(HookTrigger::PostCommit).outcome,
            RunOutcome::Completed
        );
        let rejected = RunReport::rejected("no executables");
        assert_eq!(rejected.outcome, RunOutcome::Rejected);
        assert_eq!(rejected.reason.as_deref(), Some("no executables"));
    }

    #[tokio::test]
    async fn without_a_hooks_role_components_are_refused() {
        let err = NoHooksRole.validate(b"\0asm").await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unavailable);
        assert_eq!(supported_component().world, "upload-hook");
    }
}
