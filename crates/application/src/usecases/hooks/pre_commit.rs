//! The pre-commit hook point (decision C17): every upload path calls [`pre_commit`] after its
//! access checks and before its commit transaction, so no transaction (and no event, which
//! would hold the feed's safe watermark) is open while a hook runs.
//!
//! What runs: the tenant's enabled `pre_commit` bindings whose filter matches the upload (its
//! folder's subtree, MIME type and size), in priority order then ID, each run once with the
//! pre-commit budget; the first rejection wins; a run that fails (an error outcome, writes it
//! could not make, or no run at all such as without a hooks role) rejects with the generic
//! reason unless its binding fails open. Every run gets a `hook_runs` row, and every rejecting
//! or failing run a `hook.failed` event, in their own transaction after the runs: an accepted
//! upload's commit then follows, a rejected one never happens.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use rustdrive_domain::hook::GENERIC_REJECTION;
use rustdrive_domain::{
    DriveId, EgressAllowlist, EventKind, HookName, HookRunId, HookRunRecord, HookTrigger, NewEvent,
    NodeId, RunOutcome, TenantId, UploadFacts, UploadTarget, VersionId, sanitize_reason,
};
use serde_json::{Map, Value};

use super::apply;
use super::content::HookContent;
use super::host::{StoredComponent, UploadHost};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::{AnnotationWrite, BoundHook, FileInfo, HookHost, HookRun, RunReport};
use crate::uow::Tx;
use crate::usecases::Services;

/// The upload a pre-commit run looks at.
#[derive(Debug, Clone)]
pub struct PreCommitInput<'a> {
    /// Where the upload goes, as the request named it; the commit locates it again.
    pub target: &'a UploadTarget,
    pub mime_type: &'a str,
    pub content: HookContent,
}

/// What one accepted run asks to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookWrites {
    /// The component's name: metadata goes to namespace `hook.<name>`.
    pub hook: HookName,
    pub metadata: Option<Map<String, Value>>,
    pub labels: Vec<String>,
    pub annotations: Vec<AnnotationWrite>,
}

impl HookWrites {
    pub fn is_empty(&self) -> bool {
        self.metadata.is_none() && self.labels.is_empty() && self.annotations.is_empty()
    }

    /// What `report` of hook `hook` asks to write.
    pub(crate) fn of(hook: &HookName, report: &RunReport) -> Self {
        Self {
            hook: hook.clone(),
            metadata: report.metadata.clone(),
            labels: report.labels.clone(),
            annotations: report.annotations.clone(),
        }
    }
}

/// An upload every pre-commit hook accepted: the IDs the commit must use (the hooks saw
/// them) and the accepted runs' writes, applied by the commit before its events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accepted {
    /// The new file's pre-allocated ID, or the existing file's.
    pub node_id: NodeId,
    pub version_id: VersionId,
    pub writes: Vec<HookWrites>,
}

/// Runs the tenant's pre-commit hooks over the upload. Fails with 422 `hook_rejected`
/// carrying the (sanitized) reason of the first rejecting hook; a hook that fails without
/// `fail_open` rejects with the generic reason. Opens only short transactions.
pub async fn pre_commit(
    s: &Services,
    ctx: &RequestContext,
    input: PreCommitInput<'_>,
) -> Result<Accepted, AppError> {
    let existing = match input.target {
        UploadTarget::NewFile { .. } => None,
        UploadTarget::NewVersion { file } => Some(*file),
    };
    let mut accepted = Accepted {
        node_id: existing.unwrap_or_else(|| NodeId::from_uuid(s.ids.next())),
        version_id: VersionId::from_uuid(s.ids.next()),
        writes: Vec::new(),
    };
    let Some(plan) = plan(s, ctx.tenant, &input, &accepted).await? else {
        return Ok(accepted);
    };
    let host = UploadHost::new(s, ctx.tenant, &input.content, existing);
    let mut runs = Vec::new();
    let mut rejection = None;
    for hook in &plan.hooks {
        let report = run_hook(s, &plan.run(hook, HookTrigger::PreCommit), &host).await;
        let report = apply::screen(s, ctx.tenant, &hook.component.name, report).await?;
        let verdict = decide(hook, &report);
        runs.push((hook, report));
        match verdict {
            Ok(writes) => accepted.writes.extend(writes),
            Err(err) => {
                rejection = Some(err);
                break;
            }
        }
    }
    let file = match (&rejection, existing) {
        (None, _) => (Some(accepted.node_id), Some(accepted.version_id)),
        (Some(_), file) => (file, None),
    };
    record_runs(s, &plan.anchor, file, &runs).await?;
    rejection.map_or(Ok(accepted), Err)
}

/// Runs `run`; a run that could not start (503) is reported as `crashed`, with why, and one
/// whose outcome does not belong to its trigger as `failed`.
pub(crate) async fn run_hook(s: &Services, run: &HookRun, host: &dyn HookHost) -> RunReport {
    let report = s
        .hooks
        .run(run.clone(), host)
        .await
        .unwrap_or_else(|err| RunReport {
            error: Some(format!("no run: {}", err.detail())),
            ..RunReport::ended(RunOutcome::Crashed)
        });
    fit_trigger(run.trigger, report)
}

/// `report`, or a `failed` run writing nothing when its outcome is not one of `trigger`'s
/// (`accepted`/`rejected` before the commit, `completed` after), so a confused hooks role
/// fails closed.
fn fit_trigger(trigger: HookTrigger, report: RunReport) -> RunReport {
    let fits = match report.outcome {
        RunOutcome::Accepted | RunOutcome::Rejected => trigger != HookTrigger::PostCommit,
        RunOutcome::Completed => trigger != HookTrigger::PreCommit,
        _ => true,
    };
    if fits {
        return report;
    }
    RunReport {
        error: Some(format!(
            "unexpected outcome {} for trigger {}",
            report.outcome.as_str(),
            trigger.as_str()
        )),
        fuel: report.fuel,
        duration: report.duration,
        logs: report.logs,
        ..RunReport::ended(RunOutcome::Failed)
    }
}

/// The hooks to run and what they are told, or `None` when no binding matches the upload.
pub(crate) struct Plan {
    pub hooks: Vec<BoundHook>,
    pub file: FileInfo,
    pub allowlist: EgressAllowlist,
    pub anchor: Anchor,
    tenant: TenantId,
    uow: Arc<dyn crate::uow::UnitOfWork>,
    limits: super::HookSettings,
}

impl Plan {
    /// A plan over an existing file (post-commit).
    pub(crate) fn of(
        s: &Services,
        tenant: TenantId,
        (hooks, file, allowlist): (Vec<BoundHook>, FileInfo, EgressAllowlist),
        anchor: Anchor,
    ) -> Self {
        Self {
            hooks,
            file,
            allowlist,
            anchor,
            tenant,
            uow: s.uow.clone(),
            limits: s.settings.hooks,
        }
    }

    /// The run of `hook` over the plan's file.
    pub(crate) fn run(&self, hook: &BoundHook, trigger: HookTrigger) -> HookRun {
        HookRun {
            tenant: self.tenant,
            component: hook.component.id,
            hook: hook.component.name.clone(),
            sha256: hook.component.sha256.clone(),
            source: Arc::new(StoredComponent {
                uow: self.uow.clone(),
                tenant: self.tenant,
                id: hook.component.id,
            }),
            trigger,
            file: self.file.clone(),
            limits: self.limits.limits(trigger),
            allowlist: self.allowlist.clone(),
        }
    }
}

/// The bindings of `trigger` whose filter matches `facts`, in run order.
pub(crate) async fn matching(
    tx: &mut dyn Tx,
    tenant: TenantId,
    trigger: HookTrigger,
    facts: &UploadFacts<'_>,
) -> Result<Vec<BoundHook>, AppError> {
    let mut hooks = tx.hook_bindings().enabled(tenant, trigger).await?;
    hooks.retain(|hook| hook.binding.filter.matches(facts));
    Ok(hooks)
}

async fn plan(
    s: &Services,
    tenant: TenantId,
    input: &PreCommitInput<'_>,
    ids: &Accepted,
) -> Result<Option<Plan>, AppError> {
    let mut tx = s.uow.begin().await?;
    let bound = tx
        .hook_bindings()
        .any_enabled(tenant, HookTrigger::PreCommit);
    if !bound.await? {
        return Ok(None);
    }
    let place = placement(tx.as_mut(), tenant, input.target).await?;
    let size = input.content.size();
    let facts = UploadFacts {
        folder_lineage: &place.lineage,
        mime_type: input.mime_type,
        size,
    };
    let hooks = matching(tx.as_mut(), tenant, HookTrigger::PreCommit, &facts).await?;
    if hooks.is_empty() {
        return Ok(None);
    }
    let allowlist = tx.egress_settings().allowlist(tenant).await?;
    drop(tx);
    let file = FileInfo {
        node_id: ids.node_id,
        version_id: ids.version_id,
        name: place.name.clone(),
        mime: input.mime_type.to_owned(),
        size,
        path: place.path,
    };
    Ok(Some(Plan {
        hooks,
        file,
        allowlist,
        anchor: place.anchor,
        tenant,
        uow: s.uow.clone(),
        limits: s.settings.hooks,
    }))
}

/// What a run's `hook.*` event is about: the file, or for a new file its folder and name.
#[derive(Debug, Clone)]
pub(crate) struct Anchor {
    pub drive: DriveId,
    pub node: NodeId,
    pub name: String,
}

/// Where an upload lands.
pub(crate) struct Placement {
    pub name: String,
    /// The `/`-separated path from the drive root (the root's own name left out).
    pub path: String,
    /// The target folder followed by its ancestors, for binding filters.
    pub lineage: Vec<NodeId>,
    pub anchor: Anchor,
}

/// Where `target` lands. Not found if the target is gone; the commit would refuse it anyway.
pub(crate) async fn placement(
    tx: &mut dyn Tx,
    tenant: TenantId,
    target: &UploadTarget,
) -> Result<Placement, AppError> {
    let (folder, name, anchor) = match target {
        UploadTarget::NewFile { parent, name } => (*parent, name.as_str().to_owned(), *parent),
        UploadTarget::NewVersion { file } => {
            let node = tx.tree().get(tenant, *file).await?;
            let node = node.ok_or_else(AppError::not_found)?;
            let parent = node.parent.ok_or_else(AppError::not_found)?;
            (parent, node.name.as_str().to_owned(), *file)
        }
    };
    let mut chain = tx.tree().ancestors(tenant, folder).await?;
    chain.push(folder);
    let nodes = tx.tree().get_many(tenant, &chain).await?;
    let drive = nodes
        .iter()
        .find(|n| n.id == folder)
        .map(|n| n.drive)
        .ok_or_else(AppError::not_found)?;
    let names: HashMap<NodeId, String> = nodes
        .into_iter()
        .map(|n| (n.id, n.name.as_str().to_owned()))
        .collect();
    let mut path = String::new();
    for id in chain.iter().skip(1) {
        path.push('/');
        path.push_str(names.get(id).map_or("", String::as_str));
    }
    path.push('/');
    path.push_str(&name);
    chain.reverse();
    Ok(Placement {
        anchor: Anchor {
            drive,
            node: anchor,
            name: name.clone(),
        },
        name,
        path,
        lineage: chain,
    })
}

/// What one run's report means for the upload: its writes if it accepted, a rejection
/// otherwise. A failed run fails closed unless its binding fails open.
fn decide(hook: &BoundHook, report: &RunReport) -> Result<Option<HookWrites>, AppError> {
    if report.outcome.is_error() {
        // A failed or impossible run decides nothing for a fail-open binding.
        if hook.binding.fail_open {
            return Ok(None);
        }
        return Err(AppError::hook_rejected(GENERIC_REJECTION));
    }
    if report.outcome == RunOutcome::Rejected {
        let reason = report.reason.as_deref().unwrap_or(GENERIC_REJECTION);
        return Err(AppError::hook_rejected(sanitize_reason(reason)));
    }
    let writes = HookWrites::of(&hook.component.name, report);
    Ok((!writes.is_empty()).then_some(writes))
}

/// Records `runs` of pre-commit hooks about `file` (node and version, when they exist after
/// the upload) in one transaction: a row each, and `hook.failed` for each that rejected or
/// failed.
///
/// The rows are written before the commit, so an accepted upload whose commit then fails
/// (a name conflict, the depth limit, a database error) leaves rows naming a node and version
/// that never existed; `hook_runs` has no foreign keys to them by design.
async fn record_runs(
    s: &Services,
    anchor: &Anchor,
    file: (Option<NodeId>, Option<VersionId>),
    runs: &[(&BoundHook, RunReport)],
) -> Result<(), AppError> {
    let mut tx = s.uow.begin().await?;
    for (hook, report) in runs {
        record_run(s, tx.as_mut(), (hook, HookTrigger::PreCommit), file, report).await?;
        if report.outcome != RunOutcome::Accepted {
            let event = run_event(hook, HookTrigger::PreCommit, report, anchor);
            tx.events().append(&event).await?;
        }
    }
    tx.commit().await
}

/// Inserts the `hook_runs` row of one run.
pub(crate) async fn record_run(
    s: &Services,
    tx: &mut dyn Tx,
    (hook, trigger): (&BoundHook, HookTrigger),
    (node, version): (Option<NodeId>, Option<VersionId>),
    report: &RunReport,
) -> Result<(), AppError> {
    let record = HookRunRecord {
        id: HookRunId::from_uuid(s.ids.next()),
        tenant: hook.binding.tenant,
        binding: Some(hook.binding.id),
        component: hook.component.id,
        trigger,
        node,
        version,
        outcome: report.outcome,
        reason: reason(report),
        fuel: report.fuel,
        duration_ms: millis(report.duration),
        error: report.error.clone(),
        at: s.clock.now(),
    };
    tx.hook_runs().insert(&record).await
}

/// The `hook.completed` or `hook.failed` event of one run: who ran and how it ended, never
/// what it wrote or its error details.
pub(crate) fn run_event(
    hook: &BoundHook,
    trigger: HookTrigger,
    report: &RunReport,
    anchor: &Anchor,
) -> NewEvent {
    let kind = match report.outcome {
        RunOutcome::Accepted | RunOutcome::Completed => EventKind::HookCompleted,
        _ => EventKind::HookFailed,
    };
    let mut event = NewEvent::new(hook.binding.tenant, kind, None)
        .drive(anchor.drive)
        .node_id(anchor.node)
        .field("name", anchor.name.as_str())
        .field("binding", hook.binding.id.to_string())
        .field("component", hook.component.id.to_string())
        .field("version", hook.component.version)
        .field("trigger", trigger.as_str())
        .field("outcome", report.outcome.as_str());
    if let Some(reason) = reason(report) {
        event = event.field("reason", reason);
    }
    event
}

/// A rejection's reason as the uploader sees it; other outcomes keep theirs to the run row's
/// `error`.
fn reason(report: &RunReport) -> Option<String> {
    (report.outcome == RunOutcome::Rejected)
        .then(|| sanitize_reason(report.reason.as_deref().unwrap_or(GENERIC_REJECTION)))
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
