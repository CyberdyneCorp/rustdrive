//! Retention policies and legal holds over the REST API, with their mapping to the view models.

use rustdrive_client::types::ErrorCode;
use rustdrive_client::types::legal_holds::{
    AddHoldTargetsRequest, HeldTarget as ApiHeld, HoldChange as ApiChange, HoldFilter,
    HoldOn as ApiHoldOn, HoldTarget as ApiTarget, HoldTargetKind, LegalHold, ListHoldsQuery,
    PlaceHoldRequest, ReleaseHoldRequest,
};
use rustdrive_client::types::retention::{
    EffectiveNumber, EffectiveRetention, Forever, PreviewRetentionRequest,
    PutRetentionPolicyRequest, RetentionPolicy, RetentionPreview, RetentionRevision,
    RetentionRules, TENANT_SCOPE, TrashDays,
};
use uuid::Uuid;

use super::{PAGE_SIZE, mapped, page};
use crate::remote::admin::types::{
    Applied, Due, Effective, HeldTarget, Hold, HoldChange, HoldOn, HoldTarget, Lifted, NewHold,
    Page, Policy, PolicyChange, PolicyOutcome, PolicyPreview, PolicyScope, Rules, Source,
    TrashPeriod, Waiting,
};
use crate::remote::http::HttpRemote;
use crate::remote::{RemoteError, RemoteResult, Secret};

pub(super) async fn policies(http: &HttpRemote) -> RemoteResult<Vec<Policy>> {
    let list = http.client().await?.list_retention_policies().await?;
    list.policies.into_iter().map(policy).collect()
}

pub(super) async fn get_policy(http: &HttpRemote, scope: PolicyScope) -> RemoteResult<Policy> {
    let client = http.client().await?;
    policy(client.get_retention_policy(&wire_scope(scope)).await?)
}

pub(super) async fn preview(
    http: &HttpRemote,
    scope: PolicyScope,
    rules: Rules,
) -> RemoteResult<PolicyPreview> {
    let request = PreviewRetentionRequest {
        scope: wire_scope(scope),
        rules: wire_rules(rules),
    };
    let client = http.client().await?;
    preview_of(client.preview_retention_policy(&request).await?)
}

pub(super) async fn put_policy(
    http: &HttpRemote,
    change: PolicyChange,
) -> RemoteResult<PolicyOutcome> {
    let request = PutRetentionPolicyRequest {
        rules: wire_rules(change.rules),
        confirmation_token: change.token.map(|token| token.expose().to_owned()),
    };
    let scope = wire_scope(change.scope);
    let client = http.client().await?;
    match client.put_retention_policy(&scope, &request).await {
        Ok(stored) => Ok(PolicyOutcome::Stored(Box::new(policy(stored)?))),
        Err(error) if error.code() == Some(ErrorCode::ConfirmationInvalid) => {
            Ok(PolicyOutcome::PreviewAgain)
        }
        Err(error) => Err(error.into()),
    }
}

pub(super) async fn cancel_change(http: &HttpRemote, scope: PolicyScope) -> RemoteResult<()> {
    let client = http.client().await?;
    client.cancel_retention_change(&wire_scope(scope)).await?;
    Ok(())
}

pub(super) async fn holds(
    http: &HttpRemote,
    lifted: bool,
    token: Option<String>,
) -> RemoteResult<Page<Hold>> {
    let query = ListHoldsQuery {
        state: Some(if lifted {
            HoldFilter::All
        } else {
            HoldFilter::Active
        }),
        page_size: Some(PAGE_SIZE),
        page_token: token,
    };
    let list = http.client().await?.list_legal_holds(&query).await?;
    Ok(mapped(list.holds, list.next_page_token, hold))
}

pub(super) async fn place(http: &HttpRemote, new: NewHold) -> RemoteResult<HoldChange> {
    let request = PlaceHoldRequest {
        name: new.name,
        reason: new.reason,
        targets: new.targets.into_iter().map(wire_on).collect(),
    };
    let change = http.client().await?.place_legal_hold(&request).await?;
    Ok(hold_change(change))
}

pub(super) async fn targets(
    http: &HttpRemote,
    hold: Uuid,
    token: Option<String>,
) -> RemoteResult<Page<HeldTarget>> {
    let client = http.client().await?;
    let list = client.list_legal_hold_targets(hold, &page(token)).await?;
    Ok(mapped(list.targets, list.next_page_token, held))
}

pub(super) async fn add_targets(
    http: &HttpRemote,
    hold: Uuid,
    targets: Vec<HoldOn>,
) -> RemoteResult<HoldChange> {
    let request = AddHoldTargetsRequest {
        targets: targets.into_iter().map(wire_on).collect(),
    };
    let client = http.client().await?;
    Ok(hold_change(
        client.add_legal_hold_targets(hold, &request).await?,
    ))
}

pub(super) async fn lift(
    http: &HttpRemote,
    id: Uuid,
    name: String,
    reason: String,
) -> RemoteResult<Hold> {
    let request = ReleaseHoldRequest {
        reason,
        confirm_name: name,
    };
    let client = http.client().await?;
    Ok(hold(client.release_legal_hold(id, &request).await?))
}

fn wire_scope(scope: PolicyScope) -> String {
    match scope {
        PolicyScope::Organization => TENANT_SCOPE.to_owned(),
        PolicyScope::Folder(id) => id.to_string(),
    }
}

fn scope_of(scope: &str) -> RemoteResult<PolicyScope> {
    if scope == TENANT_SCOPE {
        return Ok(PolicyScope::Organization);
    }
    let id = scope.parse().map_err(|_| RemoteError::Protocol {
        message: format!("`{scope}` is not a policy scope"),
    })?;
    Ok(PolicyScope::Folder(id))
}

/// Every rule, set or not: the server replaces them all.
fn wire_rules(rules: Rules) -> RetentionRules {
    RetentionRules {
        trash_days: rules.trash.map(|period| match period {
            TrashPeriod::Days(days) => TrashDays::Days(days),
            TrashPeriod::Forever => TrashDays::Forever(Forever::Forever),
        }),
        version_keep_last: rules.keep_last,
        version_keep_days: rules.keep_days,
    }
}

fn period(days: TrashDays) -> TrashPeriod {
    match days {
        TrashDays::Days(days) => TrashPeriod::Days(days),
        TrashDays::Forever(_) => TrashPeriod::Forever,
    }
}

fn rules_of(rules: RetentionRules) -> Rules {
    Rules {
        trash: rules.trash_days.map(period),
        keep_last: rules.version_keep_last,
        keep_days: rules.version_keep_days,
    }
}

fn source(source: &str) -> RemoteResult<Source> {
    if source == "installation" {
        return Ok(Source::Installation);
    }
    scope_of(source).map(Source::Policy)
}

fn number(number: Option<EffectiveNumber>) -> RemoteResult<Option<Applied<u32>>> {
    number
        .map(|number| {
            Ok(Applied {
                value: number.value,
                source: source(&number.source)?,
            })
        })
        .transpose()
}

fn effective(effective: EffectiveRetention) -> RemoteResult<Effective> {
    Ok(Effective {
        trash: Applied {
            value: period(effective.trash_days.value),
            source: source(&effective.trash_days.source)?,
        },
        keep_last: number(effective.version_keep_last)?,
        keep_days: number(effective.version_keep_days)?,
    })
}

fn waiting(revision: RetentionRevision) -> Waiting {
    Waiting {
        rules: rules_of(revision.rules),
        effective_at: revision.effective_at,
        by: revision.created_by,
    }
}

fn policy(policy: RetentionPolicy) -> RemoteResult<Policy> {
    Ok(Policy {
        scope: scope_of(&policy.scope)?,
        rules: policy
            .in_force
            .map(|revision| rules_of(revision.rules))
            .unwrap_or_default(),
        waiting: policy.pending.map(waiting),
        effective: effective(policy.effective)?,
    })
}

fn preview_of(preview: RetentionPreview) -> RemoteResult<PolicyPreview> {
    Ok(PolicyPreview {
        current: policy(preview.current)?,
        shortens: preview.shortens,
        effective_at: preview.effective_at,
        due: Due {
            trashed_items: preview.due.trashed_items,
            trashed_bytes: preview.due.trashed_bytes,
            versions: preview.due.versions,
            version_bytes: preview.due.version_bytes,
        },
        token: preview.confirmation_token.map(Secret::new),
        expires_at: preview.expires_at,
    })
}

fn wire_on(on: HoldOn) -> ApiHoldOn {
    match on {
        HoldOn::Node(id) => ApiHoldOn::NodeId(id),
        HoldOn::Drive(id) => ApiHoldOn::DriveId(id),
        HoldOn::User(subject) => ApiHoldOn::User(subject),
    }
}

fn target(target: ApiTarget) -> HoldTarget {
    let kind = match target.kind {
        HoldTargetKind::File => "file",
        HoldTargetKind::Folder => "folder",
        HoldTargetKind::Drive => "drive",
        HoldTargetKind::User => "user",
    };
    let node = target.node_id.map(|id| id.to_string());
    HoldTarget {
        kind,
        id: node.or(target.user).unwrap_or_default(),
    }
}

fn held(held: ApiHeld) -> HeldTarget {
    HeldTarget {
        target: target(held.target),
        moved: held.derived,
        added_by: held.added_by,
        added_at: held.added_at,
    }
}

fn hold(hold: LegalHold) -> Hold {
    Hold {
        id: hold.id,
        name: hold.name,
        reason: hold.reason,
        placed_by: hold.placed_by,
        placed_at: hold.placed_at,
        lifted: hold.release.map(|release| Lifted {
            by: release.by,
            at: release.at,
            reason: release.reason,
        }),
        targets: hold.targets,
        moved: hold.derived_targets,
    }
}

fn hold_change(change: ApiChange) -> HoldChange {
    HoldChange {
        hold: hold(change.hold),
        added: change.added.len(),
        partly_deleted: change.partly_deleted.into_iter().map(target).collect(),
    }
}
