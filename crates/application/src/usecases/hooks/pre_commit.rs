//! The pre-commit hook point (decision C17): every upload path calls [`pre_commit`] after its
//! access checks and before its commit transaction, so no transaction (and no event, which
//! would hold the feed's safe watermark) is open while a hook runs.
//!
//! What runs: the tenant's enabled `pre_commit` bindings whose filter matches the upload (its
//! folder's subtree, MIME type and size), in priority order then ID, each run once with the
//! pre-commit budget; the first rejection wins; a run that fails (an error outcome, or no run
//! at all such as without a hooks role) rejects with the generic reason unless its binding
//! fails open. `hook_runs` rows and `hook.failed` events arrive with W2-HOOK-PIPELINE.

use std::collections::HashMap;
use std::sync::Arc;

use rustdrive_domain::hook::GENERIC_REJECTION;
use rustdrive_domain::{
    EgressAllowlist, HookName, HookTrigger, NodeId, RunOutcome, UploadFacts, UploadTarget,
    VersionId, sanitize_reason,
};
use serde_json::{Map, Value};

use super::content::HookContent;
use super::host::{StoredComponent, UploadHost};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::{AnnotationWrite, BoundHook, FileInfo, HookRun, RunReport};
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
/// `fail_open` rejects with the generic reason. Opens only short read transactions.
pub async fn pre_commit(
    s: &Services,
    ctx: &RequestContext,
    input: PreCommitInput<'_>,
) -> Result<Accepted, AppError> {
    let node_id = match input.target {
        UploadTarget::NewFile { .. } => NodeId::from_uuid(s.ids.next()),
        UploadTarget::NewVersion { file } => *file,
    };
    let mut accepted = Accepted {
        node_id,
        version_id: VersionId::from_uuid(s.ids.next()),
        writes: Vec::new(),
    };
    let Some(plan) = plan(s, ctx, &input, &accepted).await? else {
        return Ok(accepted);
    };
    let host = UploadHost::new(&input.content);
    for hook in plan.hooks {
        let run = HookRun {
            tenant: ctx.tenant,
            component: hook.component.id,
            hook: hook.component.name.clone(),
            sha256: hook.component.sha256.clone(),
            source: Arc::new(StoredComponent {
                uow: s.uow.clone(),
                tenant: ctx.tenant,
                id: hook.component.id,
            }),
            trigger: HookTrigger::PreCommit,
            file: plan.file.clone(),
            limits: s.settings.hooks.limits(HookTrigger::PreCommit),
            allowlist: plan.allowlist.clone(),
        };
        let report = s.hooks.run(run, &host).await;
        if let Some(writes) = decide(&hook, report)? {
            accepted.writes.push(writes);
        }
    }
    Ok(accepted)
}

/// The hooks to run and what they are told, or `None` when no binding matches the upload.
struct Plan {
    hooks: Vec<BoundHook>,
    file: FileInfo,
    allowlist: EgressAllowlist,
}

async fn plan(
    s: &Services,
    ctx: &RequestContext,
    input: &PreCommitInput<'_>,
    ids: &Accepted,
) -> Result<Option<Plan>, AppError> {
    let mut tx = s.uow.begin().await?;
    let mut hooks = tx
        .hook_bindings()
        .enabled(ctx.tenant, HookTrigger::PreCommit)
        .await?;
    if hooks.is_empty() {
        return Ok(None);
    }
    let place = placement(tx.as_mut(), ctx, input.target).await?;
    let facts = UploadFacts {
        folder_lineage: &place.lineage,
        mime_type: input.mime_type,
        size: input.content.size(),
    };
    hooks.retain(|hook| hook.binding.filter.matches(&facts));
    if hooks.is_empty() {
        return Ok(None);
    }
    let allowlist = tx.egress_settings().allowlist(ctx.tenant).await?;
    drop(tx);
    let file = FileInfo {
        node_id: ids.node_id,
        version_id: ids.version_id,
        name: place.name,
        mime: input.mime_type.to_owned(),
        size: input.content.size(),
        path: place.path,
    };
    Ok(Some(Plan {
        hooks,
        file,
        allowlist,
    }))
}

/// Where an upload lands.
struct Placement {
    name: String,
    /// The `/`-separated path from the drive root (the root's own name left out).
    path: String,
    /// The target folder followed by its ancestors, for binding filters.
    lineage: Vec<NodeId>,
}

/// Where `target` lands. Not found if the target is gone; the commit would refuse it anyway.
async fn placement(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    target: &UploadTarget,
) -> Result<Placement, AppError> {
    let (folder, name) = match target {
        UploadTarget::NewFile { parent, name } => (*parent, name.as_str().to_owned()),
        UploadTarget::NewVersion { file } => {
            let node = tx.tree().get(ctx.tenant, *file).await?;
            let node = node.ok_or_else(AppError::not_found)?;
            let parent = node.parent.ok_or_else(AppError::not_found)?;
            (parent, node.name.as_str().to_owned())
        }
    };
    let mut chain = tx.tree().ancestors(ctx.tenant, folder).await?;
    chain.push(folder);
    let nodes = tx.tree().get_many(ctx.tenant, &chain).await?;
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
        name,
        path,
        lineage: chain,
    })
}

/// What one run's report means for the upload: its writes if it accepted, a rejection
/// otherwise. A failed run fails closed unless its binding fails open.
fn decide(
    hook: &BoundHook,
    report: Result<RunReport, AppError>,
) -> Result<Option<HookWrites>, AppError> {
    let report = match report {
        Ok(report) if !report.outcome.is_error() => report,
        // A failed or impossible run (503) decides nothing for a fail-open binding.
        _ if hook.binding.fail_open => return Ok(None),
        _ => return Err(AppError::hook_rejected(GENERIC_REJECTION)),
    };
    if report.outcome == RunOutcome::Rejected {
        let reason = report.reason.as_deref().unwrap_or(GENERIC_REJECTION);
        return Err(AppError::hook_rejected(sanitize_reason(reason)));
    }
    let writes = HookWrites {
        hook: hook.component.name.clone(),
        metadata: report.metadata,
        labels: report.labels,
        annotations: report.annotations,
    };
    Ok((!writes.is_empty()).then_some(writes))
}
