//! Operator DTOs to the operator view models (`types.rs`), one function per type, so a wire
//! change stays here. The DTOs carry no tenant content (K14), and neither do these.

use std::time::Duration;

use rustdrive_client::types::operator as api;

use crate::remote::operator::types::{
    AuditCounts, AuditState, JobBacklog, JobCounts, Move, MoveCounts, MoveDetail, MovePage,
    NodeFigures, Overview, RoutingKeys, Shard, ShardCounts, ShardFailed, ShardJobs, ShardList,
    ShardUsage, Tenant, TenantCounts, TenantDetail, TenantPage, TopTenant, Usage, UsageReport,
    Verification,
};

fn failed(rows: Vec<api::ShardFailed>) -> Vec<ShardFailed> {
    rows.into_iter()
        .map(|f| ShardFailed {
            shard: f.shard,
            reason: f.reason,
        })
        .collect()
}

pub fn overview(o: api::OperatorOverview) -> Overview {
    Overview {
        generated_at: o.generated_at,
        shards: ShardCounts {
            active: o.shards.active,
            draining: o.shards.draining,
            retired: o.shards.retired,
            ready: o.shards.ready,
            unready: o.shards.unready,
        },
        tenants: TenantCounts {
            provisioning: o.tenants.provisioning,
            active: o.tenants.active,
            moving: o.tenants.moving,
        },
        moves: MoveCounts {
            unfinished: o.moves.unfinished,
            by_step: o.moves.by_step.into_iter().collect(),
        },
        jobs: JobCounts {
            queued: o.jobs.queued,
            running: o.jobs.running,
            dead: o.jobs.dead,
            oldest_due: o.jobs.oldest_due_seconds.map(Duration::from_secs),
        },
        audit: AuditCounts {
            failed: o.audit.failed,
            never_verified: o.audit.never_verified,
        },
        usage: Usage {
            bytes: o.usage.bytes,
            blobs: o.usage.blobs,
            // The wire sums the quotas that are set: 0 when none is.
            quota_bytes: (o.usage.quota_bytes > 0).then_some(o.usage.quota_bytes),
        },
        node: NodeFigures {
            version: o.node.version,
            roles: o.node.roles,
            started_at: o.node.started_at,
            upload_bytes: o.node.upload_bytes,
            download_bytes: o.node.download_bytes,
        },
        shards_failed: failed(o.shards_failed),
    }
}

pub fn shard_list(list: api::OperatorShardList) -> ShardList {
    let shards = list.shards.into_iter().map(|s| Shard {
        id: s.id,
        state: s.state,
        accepts_tenants: s.accepts_tenants,
        weight: s.weight,
        tenants: s.tenants,
        ready: s.ready,
        reason: s.reason,
    });
    ShardList {
        generated_at: list.generated_at,
        shards: shards.collect(),
    }
}

fn tenant(t: api::OperatorTenant) -> Tenant {
    Tenant {
        tenant_id: t.tenant_id,
        org_id: t.org_id,
        shard: t.shard,
        epoch: t.epoch,
        state: t.state,
        bytes: t.bytes,
        blobs: t.blobs,
        quota_bytes: t.quota_bytes,
        routing_keys: RoutingKeys {
            share_link: t.routing_keys.share_link,
            file_request: t.routing_keys.file_request,
            access_key: t.routing_keys.access_key,
            site_slug: t.routing_keys.site_slug,
        },
    }
}

pub fn tenant_page(page: api::OperatorTenantPage) -> TenantPage {
    TenantPage {
        generated_at: page.generated_at,
        tenants: page.tenants.into_iter().map(tenant).collect(),
        next_page_token: page.next_page_token,
        shards_failed: failed(page.shards_failed),
    }
}

pub fn tenant_detail(d: api::OperatorTenantDetail) -> TenantDetail {
    let audit = d.audit.map(|a| AuditState {
        head_seq: a.head_seq,
        verified_seq: a.verified_seq,
        verified_at: a.verified_at,
        status: a.status,
        failed_seq: a.failed_seq,
    });
    TenantDetail {
        generated_at: d.generated_at,
        tenant_id: d.tenant_id,
        org_id: d.org_id,
        short_id: d.short_id,
        shard: d.shard,
        epoch: d.epoch,
        state: d.state,
        bytes: d.bytes,
        blobs: d.blobs,
        quota_bytes: d.quota_bytes,
        audit,
        moves: d.moves.into_iter().map(tenant_move).collect(),
        shards_failed: failed(d.shards_failed),
    }
}

/// A move as the server sequences it: `steps` and `step_index` come from the server, never from
/// the console's own idea of a move (K12).
fn tenant_move(m: api::OperatorMove) -> Move {
    Move {
        id: m.id,
        tenant_id: m.tenant_id,
        org_id: m.org_id,
        from: m.from,
        to: m.to,
        mode: m.mode,
        verify_mode: m.verify_mode,
        step: m.step,
        steps: m.steps,
        step_index: m.step_index.and_then(|i| usize::try_from(i).ok()),
        started_at: m.started_at,
        step_started_at: m.step_started_at,
        finished_at: m.finished_at,
        fence_attempts: m.fence_attempts,
        estimate_seconds: m.estimate_seconds,
        abort_requested: m.abort_requested,
        error: m.error,
    }
}

pub fn move_page(page: api::OperatorMovePage) -> MovePage {
    MovePage {
        generated_at: page.generated_at,
        moves: page.moves.into_iter().map(tenant_move).collect(),
        next_page_token: page.next_page_token,
    }
}

pub fn move_detail(d: api::OperatorMoveDetail) -> MoveDetail {
    MoveDetail {
        generated_at: d.generated_at,
        tenant_move: tenant_move(d.tenant_move),
        fenced_at: d.fenced_at,
        force: d.force,
        lease_held: d.lease_held,
        started_by: d.started_by,
        verification: d.verification.map(|v| Verification {
            tables_checked: v.tables_checked,
            tables_differing: v.tables_differing,
        }),
        sync_restarts: d.sync_restarts,
        pass1_chunks: d.pass1_chunks,
    }
}

pub fn usage(u: api::OperatorUsage) -> UsageReport {
    let shards = u.shards.into_iter().map(|s| ShardUsage {
        shard: s.shard,
        bytes: s.bytes,
        blobs: s.blobs,
        tenants: s.tenants,
    });
    let top = u.top.into_iter().map(|t| TopTenant {
        tenant_id: t.tenant_id,
        org_id: t.org_id,
        shard: t.shard,
        bytes: t.bytes,
        blobs: t.blobs,
        quota_bytes: t.quota_bytes,
    });
    UsageReport {
        generated_at: u.generated_at,
        shards: shards.collect(),
        top: top.collect(),
        shards_failed: failed(u.shards_failed),
    }
}

pub fn jobs(j: api::OperatorJobs) -> JobBacklog {
    let rows = j.rows.into_iter().map(|r| ShardJobs {
        shard: r.shard,
        kind: r.kind,
        queued: r.queued,
        running: r.running,
        dead: r.dead,
        oldest_due: r.oldest_due_seconds.map(Duration::from_secs),
    });
    JobBacklog {
        generated_at: j.generated_at,
        rows: rows.collect(),
        shards_failed: failed(j.shards_failed),
    }
}

#[cfg(test)]
mod tests {
    use time::OffsetDateTime;

    use super::*;

    #[test]
    fn an_unset_quota_total_is_none_and_ages_are_durations() {
        let at = OffsetDateTime::UNIX_EPOCH;
        let wire = api::OperatorOverview {
            generated_at: at,
            shards: api::ShardCounts::default(),
            tenants: api::TenantCounts::default(),
            moves: api::MoveCounts {
                unfinished: 1,
                by_step: [("syncing".to_owned(), 1)].into(),
            },
            jobs: api::JobTotals {
                oldest_due_seconds: Some(90),
                ..api::JobTotals::default()
            },
            audit: api::AuditTotals::default(),
            usage: api::UsageTotals::default(),
            node: api::NodeFigures {
                version: "1".into(),
                roles: vec!["api".into()],
                started_at: at,
                upload_bytes: 0,
                download_bytes: 0,
            },
            shards_failed: vec![api::ShardFailed {
                shard: "s3".into(),
                reason: "timeout".into(),
            }],
        };
        let overview = overview(wire);
        assert_eq!(overview.usage.quota_bytes, None);
        assert_eq!(overview.jobs.oldest_due, Some(Duration::from_secs(90)));
        assert_eq!(overview.moves.by_step, [("syncing".to_owned(), 1)]);
        assert_eq!(overview.shards_failed[0].reason, "timeout");
    }
}
