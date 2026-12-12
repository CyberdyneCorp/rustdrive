//! API types to the admin view models (`types.rs`), one function per type, so a wire change
//! stays here.

use std::fmt::Write as _;

use rustdrive_client::types::access_keys as api_keys;
use rustdrive_client::types::admin as api;
use rustdrive_client::types::anchoring as api_anchoring;
use rustdrive_client::types::bucket_aliases::BucketAlias as ApiAlias;
use rustdrive_client::types::credits as api_credits;
use rustdrive_client::types::hooks as api_hooks;
use rustdrive_client::types::sharing::{Group as ApiGroup, GroupMember};
use rustdrive_client::types::sites::Site as ApiSite;
use rustdrive_client::types::storage::RemotePinning;
use rustdrive_client::types::webhooks as api_webhooks;
use serde::Serialize;

use crate::remote::admin::types::{
    AccessKey, Anchor, Anchoring, AuditEntry, BucketAlias, Delivery, Group, HookBinding,
    HookComponent, HookRun, Job, JobState, KeyKind, LedgerEntry, Member, Pinning, Rotation,
    RotationState, Site, TestPhase, Verdict, Webhook,
};

/// A serde enum's wire name (`snake_case`), such as `skipped_unauthorized`.
pub fn wire<T: Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

pub fn job_state(state: api::JobState) -> JobState {
    match state {
        api::JobState::Queued => JobState::Queued,
        api::JobState::Running => JobState::Running,
        api::JobState::Succeeded => JobState::Succeeded,
        api::JobState::Dead => JobState::Dead,
    }
}

pub fn api_job_state(state: JobState) -> api::JobState {
    match state {
        JobState::Queued => api::JobState::Queued,
        JobState::Running => api::JobState::Running,
        JobState::Succeeded => api::JobState::Succeeded,
        JobState::Dead => api::JobState::Dead,
    }
}

pub fn job(job: api::Job) -> Job {
    Job {
        id: job.id,
        kind: job.kind,
        state: job_state(job.state),
        attempts: job.attempts,
        max_attempts: job.max_attempts,
        run_at: job.run_at,
        updated_at: job.updated_at,
        last_error: job.last_error,
    }
}

pub fn rotation(rotation: &api::KeyRotation) -> Rotation {
    Rotation {
        from_version: rotation.from_version,
        to_version: rotation.to_version,
        state: match rotation.state {
            api::RotationState::Running => RotationState::Running,
            api::RotationState::Completed => RotationState::Completed,
            api::RotationState::Failed => RotationState::Failed,
        },
        rewrapped: rotation.rewrapped,
        started_at: rotation.started_at,
        finished_at: rotation.finished_at,
    }
}

pub fn group(group: ApiGroup) -> Group {
    Group {
        id: group.id,
        name: group.name,
        members: group.member_count,
        created_by: group.created_by,
        created_at: group.created_at,
    }
}

pub fn member(member: GroupMember) -> Member {
    Member {
        subject: member.subject,
        added_by: member.added_by,
        added_at: member.added_at,
    }
}

pub fn audit_entry(entry: api::AuditEntry) -> AuditEntry {
    AuditEntry {
        seq: entry.seq,
        at: entry.at,
        actor: entry.actor,
        action: entry.action,
        target: entry.target,
    }
}

pub fn verdict(report: api::VerifyAuditReport) -> Verdict {
    let anchors = report.anchors.map(|check| {
        let mut text = format!("{}, {} checked", wire(&check.status), check.checked);
        if !check.mismatched.is_empty() {
            let _ = write!(text, ", mismatched at {:?}", check.mismatched);
        }
        if !check.missing.is_empty() {
            let _ = write!(text, ", missing {:?}", check.missing);
        }
        text
    });
    Verdict {
        ok: report.ok,
        entries_checked: report.entries_checked,
        checkpoints_checked: report.checkpoints_checked,
        checked_through: report.checked_through,
        first_failed_seq: report.first_failed_seq,
        reason: report.reason,
        anchors,
    }
}

pub fn anchoring(anchoring: api_anchoring::Anchoring) -> Anchoring {
    Anchoring {
        enabled: anchoring.enabled,
        interval_minutes: anchoring.interval_minutes,
        anchors: anchoring
            .anchors
            .into_iter()
            .map(|a| Anchor {
                checkpoint_seq: a.checkpoint_seq,
                state: wire(&a.state),
                transaction: a.bundle_tx.or(a.item_id),
                submitted_at: a.submitted_at,
            })
            .collect(),
    }
}

pub fn webhook(webhook: api_webhooks::Webhook) -> Webhook {
    Webhook {
        id: webhook.id,
        owner: webhook.owner,
        target_url: webhook.target_url,
        kinds: webhook.filter.kinds,
        active: webhook.status == api_webhooks::WebhookStatus::Active,
        disabled_reason: webhook.disabled_reason.map(|r| wire(&r)),
        failing_since: webhook.failing_since,
    }
}

pub fn delivery(delivery: api_webhooks::WebhookDelivery) -> Delivery {
    Delivery {
        at: delivery.at,
        kind: delivery.kind,
        status: wire(&delivery.status),
        attempt: delivery.attempt,
        response_code: delivery.response_code,
        error: delivery.error,
        cursor: delivery.cursor,
    }
}

pub fn component(component: api_hooks::HookComponent) -> HookComponent {
    HookComponent {
        id: component.id,
        name: component.name,
        version: component.version,
        size: component.size,
        state: wire(&component.state),
        created_at: component.created_at,
    }
}

pub fn run(run: api_hooks::HookRun) -> HookRun {
    HookRun {
        at: run.at,
        trigger: wire(&run.trigger),
        outcome: wire(&run.outcome),
        reason: run.reason,
        duration_ms: run.duration_ms,
        fuel: run.fuel,
    }
}

pub fn binding(binding: &api_hooks::HookBinding) -> HookBinding {
    HookBinding {
        id: binding.id,
        component: binding.component_id,
        trigger: wire(&binding.trigger),
        priority: binding.priority,
        enabled: binding.enabled,
        fail_open: binding.fail_open,
    }
}

pub fn phase(result: api_hooks::HookRunResult) -> TestPhase {
    TestPhase {
        outcome: wire(&result.outcome),
        reason: result.reason,
        labels: result.labels,
        logs: result.logs.into_iter().map(|line| line.message).collect(),
        duration_ms: result.duration_ms,
        fuel: result.fuel,
        error: result.error,
    }
}

pub fn ledger(entry: api_credits::LedgerEntry) -> LedgerEntry {
    LedgerEntry {
        at: entry.at,
        kind: wire(&entry.kind),
        amount: entry.amount,
        reference: entry.ref_kind.map(|r| wire(&r)),
        actor: entry.actor,
    }
}

pub fn pinning(settings: RemotePinning) -> Pinning {
    Pinning {
        endpoint: settings.endpoint,
        enabled: settings.enabled,
        token_set: settings.token_set,
        updated_by: settings.updated_by,
    }
}

pub fn alias(alias: ApiAlias) -> BucketAlias {
    BucketAlias {
        name: alias.name,
        folder: alias.folder_id,
        created_by: alias.created_by,
        created_at: alias.created_at,
    }
}

pub fn key_kind(kind: KeyKind) -> api_keys::AccessKeyKind {
    match kind {
        KeyKind::S3 => api_keys::AccessKeyKind::S3,
        KeyKind::Webdav => api_keys::AccessKeyKind::Webdav,
    }
}

pub fn access_key(key: api_keys::AccessKey) -> AccessKey {
    AccessKey {
        id: key.id,
        kind: match key.kind {
            api_keys::AccessKeyKind::S3 => KeyKind::S3,
            api_keys::AccessKeyKind::Webdav => KeyKind::Webdav,
        },
        label: key.label,
        read_only: key.read_only,
        created_at: key.created_at,
        last_used_at: key.last_used_at,
        expires_at: key.expires_at,
    }
}

pub fn site(site: ApiSite) -> Site {
    Site {
        folder: site.folder_id,
        slug: site.slug,
        target: wire(&site.target),
        state: wire(&site.state),
        url: site.url,
        published_at: site.published_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enums_keep_their_wire_names() {
        assert_eq!(
            wire(&api_webhooks::WebhookAttemptStatus::SkippedUnauthorized),
            "skipped_unauthorized"
        );
        assert_eq!(
            wire(&api_hooks::HookOutcome::LimitExceeded),
            "limit_exceeded"
        );
        for state in JobState::ALL {
            assert_eq!(job_state(api_job_state(state)), state);
            assert_eq!(wire(&api_job_state(state)), state.name());
        }
    }
}
