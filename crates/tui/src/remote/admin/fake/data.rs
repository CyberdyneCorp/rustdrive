//! The demo install's admin data (decision K6): jobs in every state, a finished rotation, two
//! groups, an audit log with anchors, webhooks with failed deliveries (one disabled by them), a
//! hook with runs and bindings, a credit ledger, remote pinning, aliases, keys and sites.

use uuid::Uuid;

use super::{FakeAdmin, at};
use crate::remote::admin::types::{
    AccessKey, Anchor, Anchoring, AuditEntry, BucketAlias, Delivery, Group, HookBinding,
    HookComponent, HookRun, Job, JobState, KeyKind, KeyStatus, LedgerEntry, Member, Pinning,
    Rotation, RotationState, Site, UsageOverview, UserUsage, Webhook,
};
use crate::remote::{StorageUsage, UsageFigure};

const GIB: u64 = 1 << 30;

/// The demo tenant.
pub const TENANT: Uuid = Uuid::from_u128(0x7e0a_0000_0000_4000_8000_0000_0000_00aa);

pub fn fill(admin: &mut FakeAdmin) {
    jobs(admin);
    admin.keys = Some(keys());
    groups(admin);
    audit(admin);
    admin.egress = Some(vec![
        "hooks.example.com".into(),
        "*.partner.example.org".into(),
        "ci.example.net".into(),
    ]);
    webhooks(admin);
    hooks(admin);
    credits(admin);
    admin.pinning = Pinning {
        endpoint: Some("https://api.pinata.example/psa".into()),
        enabled: true,
        token_set: true,
        updated_by: Some("dana".into()),
    };
    publishing(admin);
    admin.plan = UsageOverview {
        plan_status: "operator".into(),
        synced_at: Some(at(9 * 60 + 45)),
        reconciled_at: Some(at(6 * 60)),
        ..UsageOverview::default()
    };
    let users = [
        ("dana", 31 * GIB, 0, None, 0),
        ("bob", 17 * GIB, 2 * GIB, Some(20 * GIB), 80),
        ("carol", 10 * GIB, 0, Some(10 * GIB), 100),
        ("demo-user", 4 * GIB, 0, None, 0),
    ];
    admin.user_usage = users
        .into_iter()
        .map(|(subject, used, pending, cap, level)| UserUsage {
            subject: subject.into(),
            used,
            pending,
            cap,
            level,
        })
        .collect();
}

/// The demo tenant's storage: the sum of its users, under the `pro` plan's 100 GiB.
pub fn usage() -> StorageUsage {
    StorageUsage {
        tenant: UsageFigure {
            used: 62 * GIB,
            pending: 2 * GIB,
            limit: Some(100 * GIB),
            level: 0,
        },
        caller: UsageFigure {
            used: 4 * GIB,
            ..UsageFigure::default()
        },
        plan: Some("pro".into()),
        enforced: true,
    }
}

pub fn job(id: Uuid, kind: &str, state: JobState, last_error: Option<&str>) -> Job {
    let minutes = i64::try_from(id.as_u128() % 500).unwrap_or(0);
    let (attempts, max_attempts) = match state {
        JobState::Dead => (5, 5),
        JobState::Running | JobState::Succeeded => (1, 5),
        JobState::Queued => (0, 5),
    };
    Job {
        id,
        kind: kind.into(),
        state,
        attempts,
        max_attempts,
        run_at: at(9 * 60 + minutes),
        updated_at: at(9 * 60 + minutes + 2),
        last_error: last_error.map(str::to_owned),
    }
}

fn jobs(admin: &mut FakeAdmin) {
    let rows = [
        ("thumbnail", JobState::Running, None),
        ("search.index", JobState::Queued, None),
        ("search.index", JobState::Queued, None),
        (
            "webhook.deliver",
            JobState::Dead,
            Some("POST https://ci.example.net/hook: connection refused after 5 attempts"),
        ),
        (
            "virus.scan",
            JobState::Dead,
            Some("scanner unavailable: clamd did not answer within 30s"),
        ),
        ("thumbnail", JobState::Succeeded, None),
        ("ipfs.pin", JobState::Succeeded, None),
        ("arweave.archive", JobState::Queued, None),
        (
            "ipfs.pin",
            JobState::Dead,
            Some("remote pinning service answered 401: token expired"),
        ),
        ("audit.anchor", JobState::Succeeded, None),
        ("thumbnail", JobState::Succeeded, None),
        ("search.index", JobState::Running, None),
    ];
    for (kind, state, error) in rows {
        let id = admin.id();
        admin.jobs.push(job(id, kind, state, error));
    }
}

pub fn keys() -> KeyStatus {
    KeyStatus {
        tenant: TENANT,
        cipher: "xchacha20poly1305".into(),
        active_version: 3,
        rotation: Some(Rotation {
            from_version: 2,
            to_version: 3,
            state: RotationState::Completed,
            rewrapped: 18_342,
            started_at: at(-3 * 24 * 60),
            finished_at: Some(at(-3 * 24 * 60 + 14)),
        }),
    }
}

fn groups(admin: &mut FakeAdmin) {
    let spec: [(&str, &[&str]); 3] = [
        ("finance", &["alice", "carol", "dana"]),
        ("engineering", &["bob", "erin", "frank", "grace", "heidi"]),
        ("contractors", &[]),
    ];
    for (index, (name, members)) in (0_i64..).zip(spec) {
        let id = admin.id();
        admin.groups.push(Group {
            id,
            name: name.into(),
            members: u32::try_from(members.len()).unwrap_or(0),
            created_by: "root".into(),
            created_at: at(-30 * 24 * 60 + index * 60),
        });
        for (offset, subject) in (0_i64..).zip(members.iter()) {
            admin.members.push((
                id,
                Member {
                    subject: (*subject).to_owned(),
                    added_by: "root".into(),
                    added_at: at(-29 * 24 * 60 + offset * 7),
                },
            ));
        }
    }
}

fn audit(admin: &mut FakeAdmin) {
    let actions = [
        ("file.created", Some("alice")),
        ("grant.added", Some("alice")),
        ("link.created", Some("bob")),
        ("file.deleted", Some("carol")),
        ("group.member_added", Some("root")),
        ("keys.rotated", None),
        ("webhook.created", Some("dana")),
        ("checkpoint.signed", None),
    ];
    for seq in 1..=120_i64 {
        let (action, actor) = actions[usize::try_from(seq).unwrap_or(0) % actions.len()];
        admin.audit.push(AuditEntry {
            seq,
            at: at(seq * 11),
            actor: actor.map(str::to_owned),
            action: action.into(),
            target: Some(format!("node:{:04x}", seq * 37)),
        });
    }
    admin.anchoring = Some(Anchoring {
        enabled: true,
        interval_minutes: 60,
        anchors: vec![
            anchor(
                112,
                "confirmed",
                Some("bNbA3TEQVL60xlgCcqdz4ZPHFZ711cZ3hmkpGttDt_U"),
            ),
            anchor(
                96,
                "confirmed",
                Some("Zg4dHn_3vTq8wF2mVb7yC1rKx9LsE6uQpPaJ0oNiRtA"),
            ),
            anchor(
                80,
                "submitted",
                Some("Q2xv7bH9sJkLmN4pR1tUwXyZ3aB6cDeF8gHiJ0kLmNo"),
            ),
            anchor(64, "skipped_no_credits", None),
        ],
    });
}

fn anchor(seq: i64, state: &str, transaction: Option<&str>) -> Anchor {
    Anchor {
        checkpoint_seq: seq,
        state: state.into(),
        transaction: transaction.map(str::to_owned),
        submitted_at: Some(at(seq * 11 + 3)),
    }
}

fn webhooks(admin: &mut FakeAdmin) {
    let ci = admin.id();
    let audit_sink = admin.id();
    let slack = admin.id();
    admin.webhooks = vec![
        webhook(ci, "https://ci.example.net/hook", &["file.created"], None),
        webhook(
            audit_sink,
            "https://audit.partner.example.org/in",
            &[],
            None,
        ),
        webhook(
            slack,
            "https://hooks.example.com/services/T0/B0",
            &["file_request.upload_received"],
            Some("delivery_failures"),
        ),
    ];
    admin.webhooks[0].failing_since = Some(at(9 * 60 + 40));
    let attempts = [
        (ci, "file.created", "failed", Some(502), Some("bad gateway")),
        (
            ci,
            "file.created",
            "failed",
            None,
            Some("connection refused"),
        ),
        (ci, "file.created", "succeeded", Some(200), None),
        (audit_sink, "file.renamed", "succeeded", Some(204), None),
        (
            audit_sink,
            "file.deleted",
            "blocked_egress",
            None,
            Some("host not allowed"),
        ),
        (
            slack,
            "file_request.upload_received",
            "failed",
            Some(410),
            Some("gone"),
        ),
    ];
    for (index, (hook, kind, status, code, error)) in (0_i64..).zip(attempts) {
        admin.deliveries.push((
            hook,
            Delivery {
                at: at(10 * 60 - index * 3),
                kind: kind.into(),
                status: status.into(),
                attempt: u32::try_from(3 - index.min(2)).unwrap_or(1),
                response_code: code,
                error: error.map(str::to_owned),
                cursor: Some(format!("c{:06}", 900 - index)),
            },
        ));
    }
}

fn webhook(id: Uuid, url: &str, kinds: &[&str], disabled: Option<&str>) -> Webhook {
    Webhook {
        id,
        owner: "dana".into(),
        target_url: url.into(),
        kinds: kinds.iter().map(|k| (*k).to_owned()).collect(),
        active: disabled.is_none(),
        disabled_reason: disabled.map(str::to_owned),
        failing_since: disabled.map(|_| at(8 * 60)),
    }
}

fn hooks(admin: &mut FakeAdmin) {
    let scanner = admin.id();
    let tagger = admin.id();
    admin.hooks = vec![
        component(scanner, "pii-scanner", 4, 182_404, "bound"),
        component(tagger, "auto-tagger", 2, 96_118, "staged"),
    ];
    let outcomes = [
        ("pre_commit", "accepted", None, 14),
        ("pre_commit", "rejected", Some("contains a card number"), 19),
        ("test", "accepted", None, 11),
        ("pre_commit", "timeout", Some("exceeded 2000 ms"), 2_000),
    ];
    for (index, (trigger, outcome, reason, ms)) in (0_i64..).zip(outcomes) {
        admin.runs.push((
            scanner,
            HookRun {
                at: at(10 * 60 - index * 5),
                trigger: trigger.into(),
                outcome: outcome.into(),
                reason: reason.map(str::to_owned),
                duration_ms: ms,
                fuel: 40_000 + u64::try_from(index).unwrap_or(0) * 1_337,
            },
        ));
    }
    let first = admin.id();
    let second = admin.id();
    admin.bindings = vec![
        HookBinding {
            id: first,
            component: scanner,
            trigger: "pre_commit".into(),
            priority: 10,
            enabled: true,
            fail_open: false,
        },
        HookBinding {
            id: second,
            component: tagger,
            trigger: "post_commit".into(),
            priority: 0,
            enabled: false,
            fail_open: true,
        },
    ];
}

fn component(id: Uuid, name: &str, version: u32, size: u64, state: &str) -> HookComponent {
    HookComponent {
        id,
        name: name.into(),
        version,
        size,
        state: state.into(),
        created_at: at(-7 * 24 * 60 + i64::from(version) * 60),
    }
}

fn credits(admin: &mut FakeAdmin) {
    admin.balance = "2450000000000".into();
    let rows = [
        ("grant", "5000000000000", None, Some("root")),
        (
            "reserve",
            "-1800000000000",
            Some("arweave_archive"),
            Some("alice"),
        ),
        ("settle", "-1650000000000", Some("arweave_archive"), None),
        ("refund", "150000000000", Some("arweave_archive"), None),
        (
            "reserve",
            "-1250000000000",
            Some("site_snapshot"),
            Some("bob"),
        ),
        ("settle", "-1200000000000", Some("site_snapshot"), None),
        ("refund", "50000000000", Some("site_snapshot"), None),
    ];
    for (index, (kind, amount, reference, actor)) in (0_i64..).zip(rows) {
        admin.ledger.push(LedgerEntry {
            at: at(-index * 90),
            kind: kind.into(),
            amount: amount.into(),
            reference: reference.map(str::to_owned),
            actor: actor.map(str::to_owned),
        });
    }
}

fn publishing(admin: &mut FakeAdmin) {
    let reports = admin.id();
    let site = admin.id();
    admin.aliases = vec![
        BucketAlias {
            name: "reports".into(),
            folder: reports,
            created_by: "dana".into(),
            created_at: at(-10 * 24 * 60),
        },
        BucketAlias {
            name: "website-assets".into(),
            folder: site,
            created_by: "bob".into(),
            created_at: at(-5 * 24 * 60),
        },
    ];
    admin.keys_issued = vec![
        AccessKey {
            id: "RDK00000A11".into(),
            kind: KeyKind::S3,
            label: "backup job".into(),
            read_only: false,
            created_at: at(-20 * 24 * 60),
            last_used_at: Some(at(9 * 60)),
            expires_at: None,
        },
        AccessKey {
            id: "RDK00000B22".into(),
            kind: KeyKind::Webdav,
            label: "laptop finder".into(),
            read_only: true,
            created_at: at(-2 * 24 * 60),
            last_used_at: None,
            expires_at: Some(at(88 * 24 * 60)),
        },
    ];
    admin.sites = vec![
        Site {
            folder: site,
            slug: "docs".into(),
            target: "rustdrive".into(),
            state: "published".into(),
            url: "https://docs.sites.example.com/".into(),
            published_at: at(-24 * 60),
        },
        Site {
            folder: reports,
            slug: "annual-report".into(),
            target: "arweave".into(),
            state: "building".into(),
            url: "https://arweave.net/annual-report".into(),
            published_at: at(-30),
        },
    ];
}
