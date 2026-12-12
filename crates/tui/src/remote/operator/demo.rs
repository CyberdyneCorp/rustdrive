//! The demo install the fake serves (`rustdrive tui --demo`, task D.1): three shards, one
//! draining and one unready; 40 tenants; an online move in `catching_up`, a fenced move done and
//! an aborted one; and reports from which the unready shard `s3` is missing ("timeout"), so
//! every operator screen shows a partial answer.
//!
//! Everything is derived from a tenant's number, and every timestamp from [`generated_at`], so
//! frames are the same on every run.

use std::collections::BTreeMap;
use std::time::Duration;

use time::OffsetDateTime;
use uuid::Uuid;

use super::fake::Install;
use super::types::{
    AuditCounts, AuditState, JobBacklog, JobCounts, Move, MoveCounts, MoveDetail, NodeFigures,
    Overview, RoutingKeys, Shard, ShardCounts, ShardFailed, ShardJobs, ShardList, ShardUsage,
    Tenant, TenantCounts, TopTenant, Usage, UsageReport, Verification,
};

/// The online sequence, as the server sends it in `steps` (the domain's
/// `MoveStep::sequence(Online)`). Only the fake needs a copy: screens read `steps`.
const ONLINE: [&str; 13] = [
    "planned",
    "preparing",
    "syncing",
    "catching_up",
    "quiescing",
    "fencing",
    "draining",
    "final_sync",
    "verifying",
    "cutting_over",
    "post_verifying",
    "cleanup_pending",
    "done",
];

/// The fenced sequence (`MoveStep::sequence(Fenced)`).
const FENCED: [&str; 9] = [
    "planned",
    "preparing",
    "fencing",
    "draining",
    "copying",
    "verifying",
    "cutting_over",
    "cleanup_pending",
    "done",
];

const TENANTS: u32 = 40;
const GIB: u64 = 1 << 30;
/// The demo's job kinds.
const KINDS: [&str; 4] = ["audit.anchor", "blob.gc", "ipfs.pin", "site.build"];
/// The shard the reports cannot reach.
const FAILED: &str = "s3";

/// When every demo answer was generated: 2026-06-01T09:30:00Z.
pub fn generated_at() -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(1_780_306_200).unwrap_or(OffsetDateTime::UNIX_EPOCH)
}

/// `minutes` before [`generated_at`].
fn ago(minutes: i64) -> OffsetDateTime {
    generated_at() - time::Duration::minutes(minutes)
}

pub(super) fn install() -> Install {
    let tenants: Vec<Tenant> = (1..=TENANTS).map(tenant).collect();
    let moves = moves(&tenants);
    let failed = vec![ShardFailed {
        shard: FAILED.into(),
        reason: "timeout".into(),
    }];
    let usage = usage(&tenants, &failed);
    let jobs = jobs(&failed);
    Install {
        overview: Some(overview(&tenants, &usage, &jobs)),
        shards: Some(shards(&tenants)),
        audits: audits(&tenants),
        tenants,
        moves,
        usage: Some(usage),
        jobs: Some(jobs),
        failed,
    }
}

/// The demo's overview, alone (Home's tests).
pub fn demo_overview() -> Overview {
    let install = install();
    install
        .overview
        .unwrap_or_else(|| unreachable!("the demo has an overview"))
}

fn org(n: u32) -> String {
    format!("org-{n:03}")
}

fn tenant(n: u32) -> Tenant {
    let shard = match (n, n % 3) {
        // The online move copies org-007 off the draining s2.
        (7, _) | (_, 2) => "s2",
        (_, 1) => "s1",
        _ => "s3",
    };
    let state = match n {
        7 => "moving",
        40 => "provisioning",
        _ => "active",
    };
    let bytes = (u64::from(n * 37 % 53) + 1) * GIB + u64::from(n) * 12_345_678;
    let quota = match n % 4 {
        0 => None,
        1 => Some(64 * GIB),
        _ => Some(128 * GIB),
    };
    Tenant {
        tenant_id: Uuid::from_u128(0x7e4a_0000_0000_0000_0000_0000_0000_0000 + u128::from(n)),
        org_id: org(n),
        shard: shard.into(),
        epoch: i64::from(1 + n % 3),
        state: state.into(),
        bytes: Some(bytes),
        blobs: Some(bytes / 350_000),
        quota_bytes: quota,
        routing_keys: RoutingKeys {
            share_link: u64::from(n * 3 % 11),
            file_request: u64::from(n % 4),
            access_key: u64::from(n % 3),
            site_slug: u64::from(n.is_multiple_of(5)),
        },
    }
}

fn shards(tenants: &[Tenant]) -> ShardList {
    let count = |id: &str| tenants.iter().filter(|t| t.shard == id).count() as u64;
    let shard = |id: &str, state: &str, accepts, weight, ready| Shard {
        id: id.into(),
        state: String::from(state),
        accepts_tenants: accepts,
        weight,
        tenants: count(id),
        ready: Some(ready),
        reason: (!ready).then(|| "probe_timeout".into()),
    };
    ShardList {
        generated_at: generated_at(),
        shards: vec![
            shard("s1", "active", true, 100, true),
            shard("s2", "draining", false, 0, true),
            shard(FAILED, "active", true, 50, false),
        ],
    }
}

fn audits(tenants: &[Tenant]) -> BTreeMap<String, AuditState> {
    let mut audits = BTreeMap::new();
    for (index, tenant) in (1_u64..).zip(tenants) {
        let head = 1_000 + index * 97;
        let state = match tenant.org_id.as_str() {
            "org-009" => AuditState {
                head_seq: Some(head),
                verified_seq: 4_411,
                verified_at: Some(ago(42)),
                status: Some("failed".into()),
                failed_seq: Some(4_412),
            },
            "org-038" | "org-040" => AuditState {
                head_seq: Some(head),
                verified_seq: 0,
                verified_at: None,
                status: None,
                failed_seq: None,
            },
            _ => AuditState {
                head_seq: Some(head),
                verified_seq: head,
                verified_at: Some(ago(90)),
                status: Some("ok".into()),
                failed_seq: None,
            },
        };
        audits.insert(tenant.org_id.clone(), state);
    }
    audits
}

/// The three moves, newest first: org-007's online move in `catching_up`, org-021's aborted
/// fenced move, and org-012's fenced move, done.
fn moves(tenants: &[Tenant]) -> Vec<MoveDetail> {
    let id_of = |org: &str| {
        let tenant = tenants.iter().find(|t| t.org_id == org);
        tenant.map_or_else(Uuid::nil, |t| t.tenant_id)
    };
    vec![
        online_move(id_of("org-007")),
        aborted_move(id_of("org-021")),
        done_move(id_of("org-012")),
    ]
}

fn sequence(steps: &[&str]) -> Vec<String> {
    steps.iter().map(|s| String::from(*s)).collect()
}

fn online_move(tenant_id: Uuid) -> MoveDetail {
    MoveDetail {
        generated_at: generated_at(),
        tenant_move: Move {
            id: Uuid::from_u128(0x3c00_0001),
            tenant_id,
            org_id: Some(org(7)),
            from: "s2".into(),
            to: "s1".into(),
            mode: "online".into(),
            verify_mode: "full".into(),
            step: "catching_up".into(),
            steps: sequence(&ONLINE),
            step_index: Some(3),
            started_at: ago(38),
            step_started_at: ago(6),
            finished_at: None,
            fence_attempts: 0,
            estimate_seconds: Some(540),
            abort_requested: false,
            error: None,
        },
        fenced_at: None,
        force: false,
        lease_held: true,
        started_by: "cli:ops".into(),
        verification: None,
        sync_restarts: Some(1),
        pass1_chunks: Some(1_284),
    }
}

fn aborted_move(tenant_id: Uuid) -> MoveDetail {
    MoveDetail {
        generated_at: generated_at(),
        tenant_move: Move {
            id: Uuid::from_u128(0x3c00_0002),
            tenant_id,
            org_id: Some(org(21)),
            from: FAILED.into(),
            to: "s1".into(),
            mode: "fenced".into(),
            verify_mode: "full".into(),
            step: super::types::ABORTED.into(),
            steps: sequence(&FENCED),
            step_index: None,
            started_at: ago(26 * 60),
            step_started_at: ago(25 * 60),
            finished_at: Some(ago(25 * 60)),
            fence_attempts: 3,
            estimate_seconds: None,
            abort_requested: true,
            error: Some("verification found 2 differing tables".into()),
        },
        fenced_at: Some(ago(26 * 60 - 4)),
        force: false,
        lease_held: false,
        started_by: "cli:ops".into(),
        verification: Some(Verification {
            tables_checked: 31,
            tables_differing: 2,
        }),
        sync_restarts: None,
        pass1_chunks: None,
    }
}

fn done_move(tenant_id: Uuid) -> MoveDetail {
    MoveDetail {
        generated_at: generated_at(),
        tenant_move: Move {
            id: Uuid::from_u128(0x3c00_0003),
            tenant_id,
            org_id: Some(org(12)),
            from: "s1".into(),
            to: FAILED.into(),
            mode: "fenced".into(),
            verify_mode: "sample".into(),
            step: "done".into(),
            steps: sequence(&FENCED),
            step_index: Some(FENCED.len() - 1),
            started_at: ago(3 * 24 * 60),
            step_started_at: ago(3 * 24 * 60 - 12),
            finished_at: Some(ago(3 * 24 * 60 - 12)),
            fence_attempts: 1,
            estimate_seconds: None,
            abort_requested: false,
            error: None,
        },
        fenced_at: Some(ago(3 * 24 * 60 - 3)),
        force: false,
        lease_held: false,
        started_by: "cli:ops".into(),
        verification: Some(Verification {
            tables_checked: 31,
            tables_differing: 0,
        }),
        sync_restarts: None,
        pass1_chunks: None,
    }
}

/// Usage of the shards that answer, and the 20 largest of their tenants.
fn usage(tenants: &[Tenant], failed: &[ShardFailed]) -> UsageReport {
    let reachable = |t: &&Tenant| !failed.iter().any(|f| f.shard == t.shard);
    let mut shards: Vec<ShardUsage> = Vec::new();
    for tenant in tenants.iter().filter(reachable) {
        let (bytes, blobs) = (tenant.bytes.unwrap_or(0), tenant.blobs.unwrap_or(0));
        match shards.iter_mut().find(|s| s.shard == tenant.shard) {
            Some(row) => {
                row.bytes += bytes;
                row.blobs += blobs;
                row.tenants += 1;
            }
            None => shards.push(ShardUsage {
                shard: tenant.shard.clone(),
                bytes,
                blobs,
                tenants: 1,
            }),
        }
    }
    shards.sort_by(|a, b| a.shard.cmp(&b.shard));
    let mut top: Vec<TopTenant> = tenants.iter().filter(reachable).map(top_tenant).collect();
    top.sort_by_key(|t| std::cmp::Reverse(t.bytes));
    top.truncate(20);
    UsageReport {
        generated_at: generated_at(),
        shards,
        top,
        shards_failed: failed.to_vec(),
    }
}

fn top_tenant(tenant: &Tenant) -> TopTenant {
    TopTenant {
        tenant_id: tenant.tenant_id,
        org_id: tenant.org_id.clone(),
        shard: tenant.shard.clone(),
        bytes: tenant.bytes.unwrap_or(0),
        blobs: tenant.blobs.unwrap_or(0),
        quota_bytes: tenant.quota_bytes,
    }
}

fn jobs(failed: &[ShardFailed]) -> JobBacklog {
    let mut rows = Vec::new();
    for (shard, factor) in [("s1", 3_u64), ("s2", 1)] {
        for (index, kind) in (0_u64..).zip(KINDS) {
            rows.push(ShardJobs {
                shard: shard.into(),
                kind: kind.into(),
                queued: (index * 5 + 2) * factor,
                running: (index + factor) % 3,
                dead: u64::from(shard == "s1" && kind == "ipfs.pin") * 2,
                oldest_due: Some(Duration::from_secs(15 * (index + 1) * factor)),
            });
        }
    }
    JobBacklog {
        generated_at: generated_at(),
        rows,
        shards_failed: failed.to_vec(),
    }
}

fn overview(tenants: &[Tenant], usage: &UsageReport, jobs: &JobBacklog) -> Overview {
    let state = |s: &str| tenants.iter().filter(|t| t.state == s).count() as u64;
    let reachable = tenants.iter().filter(|t| t.shard != FAILED);
    let quota = reachable.filter_map(|t| t.quota_bytes);
    Overview {
        generated_at: generated_at(),
        shards: ShardCounts {
            active: 2,
            draining: 1,
            retired: 0,
            ready: 2,
            unready: 1,
        },
        tenants: TenantCounts {
            provisioning: state("provisioning"),
            active: state("active"),
            moving: state("moving"),
        },
        moves: MoveCounts {
            unfinished: 1,
            by_step: vec![("catching_up".into(), 1)],
        },
        jobs: JobCounts {
            queued: jobs.rows.iter().map(|r| r.queued).sum(),
            running: jobs.rows.iter().map(|r| r.running).sum(),
            dead: jobs.rows.iter().map(|r| r.dead).sum(),
            oldest_due: jobs.rows.iter().filter_map(|r| r.oldest_due).max(),
        },
        audit: AuditCounts {
            failed: 1,
            never_verified: 2,
        },
        usage: Usage {
            bytes: usage.shards.iter().map(|s| s.bytes).sum(),
            blobs: usage.shards.iter().map(|s| s.blobs).sum(),
            quota_bytes: Some(quota.sum()),
        },
        node: NodeFigures {
            version: "0.9.0".into(),
            roles: vec!["api".into(), "worker".into()],
            started_at: ago(5 * 24 * 60 + 130),
            upload_bytes: 734 * GIB + 112_233_445,
            download_bytes: 2_210 * GIB + 556_677_889,
        },
        shards_failed: usage.shards_failed.clone(),
    }
}
