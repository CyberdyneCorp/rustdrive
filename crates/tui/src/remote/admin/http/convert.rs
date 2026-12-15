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
use rustdrive_client::types::usage as api_usage;
use rustdrive_client::types::webhooks as api_webhooks;
use serde::Serialize;
use time::OffsetDateTime;

use crate::remote::admin::types::{
    AccessKey, Anchor, Anchoring, AuditEntry, BucketAlias, Delivery, Group, HookBinding,
    HookComponent, HookRun, Job, JobState, JobsHealth, KeyKind, KeysHealth, LedgerEntry, Member,
    Pinning, Rotation, RotationState, Site, TestPhase, UsageOverview, UserUsage, Verdict, Webhook,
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

/// Home's Jobs tile from one page of dead and one of queued jobs, at `now`.
pub fn jobs_health(dead: &api::JobList, queued: &api::JobList, now: OffsetDateTime) -> JobsHealth {
    let oldest = queued.jobs.iter().map(|job| job.run_at).min();
    JobsHealth {
        dead: dead.jobs.len() as u64,
        dead_more: dead.next_page_token.is_some(),
        queued: queued.jobs.len() as u64,
        queued_more: queued.next_page_token.is_some(),
        oldest_queued: oldest.and_then(|at| (now - at).try_into().ok()),
    }
}

/// Home's Keys tile.
pub fn keys_health(status: api::KeyStatus) -> KeysHealth {
    KeysHealth {
        active_version: status.active_kek_version,
        cipher: status.cipher,
        rotation: status.rotation.as_ref().map(rotation),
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

pub fn usage_overview(usage: api_usage::AdminUsage) -> UsageOverview {
    let figures = api_usage::Usage {
        tenant: usage.tenant,
        caller: usage.caller,
        enforced: usage.enforced,
    };
    UsageOverview {
        usage: crate::remote::http::usage::storage_usage(&figures),
        plan_status: wire(&usage.plan_status),
        expires_at: usage.entitlement_expires_at,
        synced_at: usage.synced_at,
        sync_error: usage.sync_error,
        override_bytes: usage.override_bytes,
        override_reason: usage.override_reason,
        reconciled_at: usage.reconciled_at,
    }
}

pub fn user_usage(user: api_usage::UserUsage) -> UserUsage {
    UserUsage {
        subject: user.subject,
        used: user.used_bytes,
        pending: user.pending_bytes,
        cap: user.cap_bytes,
        level: user.level,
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

    #[test]
    fn a_full_page_of_queued_jobs_says_more_and_ages_the_oldest() {
        let now = OffsetDateTime::UNIX_EPOCH + time::Duration::hours(1);
        let job = |minutes_ago: i64| api::Job {
            id: uuid::Uuid::nil(),
            kind: "thumbnail".into(),
            state: api::JobState::Queued,
            attempts: 0,
            max_attempts: 5,
            run_at: now - time::Duration::minutes(minutes_ago),
            last_error: None,
            created_at: now,
            updated_at: now,
        };
        let queued = api::JobList {
            jobs: vec![job(1), job(7), job(3)],
            next_page_token: Some("next".into()),
        };
        let none = api::JobList {
            jobs: Vec::new(),
            next_page_token: None,
        };
        let jobs = jobs_health(&none, &queued, now);
        assert_eq!((jobs.queued, jobs.queued_more), (3, true));
        assert_eq!((jobs.dead, jobs.dead_more), (0, false));
        assert_eq!(
            jobs.oldest_queued,
            Some(std::time::Duration::from_secs(420))
        );
    }

    #[test]
    fn a_key_status_maps_its_rotation() {
        let status = api::KeyStatus {
            active_kek_version: 4,
            cipher: "aes256gcm".into(),
            rotation: Some(api::KeyRotation {
                id: uuid::Uuid::nil(),
                from_version: 3,
                to_version: 4,
                state: api::RotationState::Failed,
                rewrapped: 7,
                started_at: OffsetDateTime::UNIX_EPOCH,
                finished_at: None,
            }),
        };
        let keys = keys_health(status);
        assert_eq!(keys.active_version, 4);
        let rotation = keys.rotation.unwrap();
        assert_eq!(
            (rotation.state, rotation.rewrapped),
            (RotationState::Failed, 7)
        );
    }
}
