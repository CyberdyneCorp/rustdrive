//! The restore drill of `docs/ops/sharding/backups.md`, "Legal holds after a restore" (retention
//! task 6.2), followed as it is written on served nodes: a database restored to a point before
//! its legal holds is started paused, rechecked with the audit export kept outside, given its
//! holds and policies back with the requests the recheck prints, and resumed. Nothing that was
//! held is lost, while the rest of the trash goes.
//!
//! The restore point has three of the recheck's cases ahead of it: a hold placed, a hold given
//! another target and a hold lifted. Meanwhile 40 days pass, so everything in the trash is due
//! once the holds and the policy are forgotten.
//!
//! The backup is a copy of the database made by the server, so that the test does not depend on
//! client tools of the server's version; the object store is not restored, as the guide says.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role that may create databases, and `psql`) and
//! `RUSTDRIVE_CONFORMANCE_ENDPOINT` (an S3 store with the dev credentials); skipped without them
//! unless `RUSTDRIVE_REQUIRE_DATABASE` or `RUSTDRIVE_REQUIRE_CONFORMANCE` is set (CI sets both).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::Duration;

use rustdrive_client::Client;
use rustdrive_client::types::admin::AuditQuery;
use rustdrive_client::types::legal_holds::{
    AddHoldTargetsRequest, HoldOn, LegalHold, ListHoldsQuery, ReleaseHoldRequest,
};
use rustdrive_client::types::retention::{
    Forever, PutRetentionPolicyRequest, RetentionRules, TrashDays,
};
use rustdrive_client::types::{ErrorCode, PageQuery};
use serde_json::Value;
use uuid::Uuid;

use support::node::{Node, TestDatabase};
use support::office::{
    Office, backing_services, contents, folder, new_version, personal_drive, place_hold, until,
    upload, versions,
};

const CASE: &str = "Case 2026-114";

/// The member's files at the restore point, those named after their fate in the trash.
struct Files {
    /// Held by [`CASE`], placed after the restore point: one in the trash, and a folder with a
    /// file of two versions.
    evidence: Uuid,
    matter: Uuid,
    contract: Uuid,
    /// Added after the restore point to a hold that was there.
    added: Uuid,
    /// Under a hold that was lifted after it.
    settled: Uuid,
    /// In a folder that keeps its trash forever since after it.
    letter: Uuid,
    letters: Uuid,
    /// Kept by nothing.
    rubbish: Uuid,
}

impl Files {
    async fn create(member: &Client) -> Self {
        let (_, root) = personal_drive(member).await;
        let matter = folder(member, root, "matter").await;
        let letters = folder(member, root, "letters").await;
        let files = Self {
            evidence: upload(member, root, "evidence.txt", "evidence").await,
            matter,
            contract: upload(member, matter, "contract.txt", "draft").await,
            added: upload(member, root, "added.txt", "added").await,
            settled: upload(member, root, "settled.txt", "settled").await,
            letter: upload(member, letters, "letter.txt", "letter").await,
            letters,
            rubbish: upload(member, root, "rubbish.txt", "rubbish").await,
        };
        new_version(member, files.contract, "signed").await;
        for file in files.trashed() {
            member.trash_file(file).await.unwrap();
        }
        files
    }

    fn trashed(&self) -> [Uuid; 5] {
        [
            self.evidence,
            self.added,
            self.settled,
            self.letter,
            self.rubbish,
        ]
    }
}

fn psql(url: &str, sql: &str) -> String {
    let out = Command::new("psql")
        .args([url, "-XAtq", "-v", "ON_ERROR_STOP=1", "-c", sql])
        .output()
        .expect("psql is needed");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{sql}: {stderr}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// The installation, with its export and, from the disaster on, its restored database.
struct Drill {
    // Dropped in order: the restored database after the nodes that use it.
    office: Office,
    restored: TestDatabase,
    export: PathBuf,
    _outside: tempfile::TempDir,
}

/// Before the disaster: the files with two holds, the backup, and what happened after it.
async fn until_the_disaster(office: Office, admin_url: &str) -> (Drill, Files) {
    let mut node = office.cluster.start("api,worker").await;
    let (member, counsel) = (office.member_on(&node), office.counsel_on(&node));
    let files = Files::create(&member).await;
    let growing = place_hold(&counsel, "Audit 7", &[files.matter]).await;
    let closing = place_hold(&counsel, "Old case", &[files.settled]).await;
    node.terminate();
    assert!(node.wait_exit().success());
    let restored = TestDatabase::copy_of(admin_url, office.cluster.database_url());

    let node = office.cluster.start("api,worker").await;
    let (member, counsel) = (office.member_on(&node), office.counsel_on(&node));
    let (_, root) = personal_drive(&member).await;
    let late = upload(&member, root, "late.txt", "after the restore point").await;
    change_holds(&counsel, &files, late, (&growing, &closing)).await;
    let outside = tempfile::tempdir().unwrap();
    let export = outside.path().join("audit.jsonl");
    std::fs::write(&export, export_with_the_release(&counsel).await).unwrap();
    let drill = Drill {
        office,
        restored,
        export,
        _outside: outside,
    };
    (drill, files)
}

/// What the restore forgets: a new hold, another target, a policy and, last, a lifted hold.
async fn change_holds(
    counsel: &Client,
    files: &Files,
    late: Uuid,
    (growing, closing): (&LegalHold, &LegalHold),
) {
    place_hold(counsel, CASE, &[files.evidence, files.contract, late]).await;
    let more = AddHoldTargetsRequest {
        targets: vec![HoldOn::NodeId(files.added)],
    };
    let added = counsel.add_legal_hold_targets(growing.id, &more).await;
    assert_eq!(added.unwrap().hold.targets, 2);
    let forever = PutRetentionPolicyRequest {
        rules: RetentionRules {
            trash_days: Some(TrashDays::Forever(Forever::Forever)),
            ..RetentionRules::default()
        },
        confirmation_token: None,
    };
    let scope = files.letters.to_string();
    counsel
        .put_retention_policy(&scope, &forever)
        .await
        .unwrap();
    let lift = ReleaseHoldRequest {
        reason: "settled".into(),
        confirm_name: closing.name.clone(),
    };
    counsel.release_legal_hold(closing.id, &lift).await.unwrap();
}

/// The audit export, once the audit writer has chained the last of [`change_holds`].
async fn export_with_the_release(counsel: &Client) -> String {
    until("the release in the audit log", || async {
        let export = counsel.export_audit(&AuditQuery::default()).await.unwrap();
        let export = String::from_utf8(export.bytes().await.unwrap().to_vec()).unwrap();
        export.contains("legal_hold.released").then_some(export)
    })
    .await
}

impl Drill {
    fn run(&self, args: &[&str]) -> Output {
        self.office.cluster.run(args)
    }

    /// Runs a command that must succeed and returns what it printed.
    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        let stdout = String::from_utf8(out.stdout).unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?}: {stdout}{stderr}");
        stdout
    }

    fn recheck(&self) -> Output {
        let export = self.export.to_str().unwrap();
        let command = [
            "admin",
            "retention",
            "recheck",
            "--tenant",
            &self.office.org,
        ];
        self.run(&[&command[..], &["--audit-export", export]].concat())
    }

    /// "Restoring one shard" for an installation with one database, with the pause before the
    /// first start.
    fn restore(&mut self) {
        psql(
            &self.restored.url,
            "UPDATE nodes SET trashed_at = trashed_at - interval '40 days'
             WHERE trashed_at IS NOT NULL",
        );
        let cluster = &mut self.office.cluster;
        cluster.set("RUSTDRIVE_DATABASE__URL", &self.restored.url);
        cluster.set("RUSTDRIVE_RETENTION__PAUSED", "true");
        self.ok(&["migrate"]);
        // Why such an installation skips the catalog's steps.
        let reconcile = self.run(&["admin", "catalog", "reconcile"]);
        let stderr = String::from_utf8_lossy(&reconcile.stderr);
        assert!(
            stderr.contains("the catalog is not initialized"),
            "{stderr}"
        );
        let status = self.ok(&["admin", "retention", "status"]);
        let expected = "shard s0: automatic deletion stopped (paused), database time ";
        assert!(status.starts_with(expected), "{status}");
        assert!(status.ends_with(", 2 active legal holds\n"), "{status}");
    }

    /// Sends each request the recheck printed, as it stands, with counsel's token.
    async fn send_requests(&self, node: &Node, report: &str) -> usize {
        let requests = report.lines().filter_map(|l| l.strip_prefix("  POST "));
        let mut sent = 0;
        for request in requests {
            let (path, body) = request.split_once(' ').unwrap();
            let response = reqwest::Client::new()
                .post(format!("{}{path}", node.url()))
                .bearer_auth(&self.office.counsel)
                .header("content-type", "application/json")
                .body(body.to_owned())
                .send()
                .await
                .unwrap();
            let status = response.status();
            let answer = response.text().await.unwrap();
            assert!(status.is_success(), "{request}: {status} {answer}");
            sent += 1;
        }
        sent
    }

    /// Sets the policies that the export names last for each scope.
    async fn set_policies(&self, counsel: &Client) {
        let export = std::fs::read_to_string(&self.export).unwrap();
        let entries = export
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap());
        let mut set = 0;
        for entry in entries.filter(|e| e["action"] == "retention.policy_changed") {
            let payload = &entry["payload"];
            let scope = payload["scope"].as_str().unwrap();
            let rules = serde_json::from_value(payload["rules"]["new"].clone()).unwrap();
            let request = PutRetentionPolicyRequest {
                rules,
                confirmation_token: None,
            };
            counsel.put_retention_policy(scope, &request).await.unwrap();
            set += 1;
        }
        assert_eq!(set, 1);
    }
}

/// Waits until the worker holds each of `tasks` (a task's first pass follows at once), and
/// gives the pass a moment.
async fn first_passes(node: &Node, tasks: &[&str]) {
    until("the first passes", || async {
        let metrics = node.scrape().await;
        let held = |task: &&str| {
            metrics.lines().any(|line| {
                line.starts_with("rustdrive_singleton_held{")
                    && line.contains(&format!("task=\"{task}\""))
                    && line.ends_with(" 1")
            })
        };
        tasks.iter().all(held).then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
}

async fn assert_all_here(member: &Client, files: &[Uuid]) {
    for file in files {
        let found = member.get_file(*file).await;
        assert!(found.unwrap().trashed, "{file}");
    }
}

async fn assert_gone(member: &Client, file: Uuid) {
    until("the rubbish to go", || async {
        match member.get_file(file).await {
            Ok(_) => None,
            Err(err) => {
                assert_eq!(err.code(), Some(ErrorCode::NotFound), "{err}");
                Some(())
            }
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restore_to_before_a_hold_loses_nothing_that_was_held() {
    let Some((admin_url, s3)) = backing_services() else {
        return;
    };
    let office = Office::new(&admin_url, &s3).await;
    let (mut drill, files) = until_the_disaster(office, &admin_url).await;
    drill.restore();

    // Paused, the workers delete nothing although all of the trash is due.
    let node = drill.office.cluster.start("api,worker").await;
    let (member, counsel) = (
        drill.office.member_on(&node),
        drill.office.counsel_on(&node),
    );
    first_passes(&node, &["trash.purge", "versions.prune", "blob.gc"]).await;
    assert_eq!(node.metric("rustdrive_retention_paused").await, 1);
    assert_all_here(&member, &files.trashed()).await;

    // The recheck names what is missing, and its requests bring it back.
    let out = drill.recheck();
    let report = String::from_utf8(out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(1), "{report}");
    for expected in [
        "\nplace again: \"Case 2026-114\" ",
        " (not in this database)\n",
        "\nadd targets: \"Audit 7\" ",
        "\nlift again: \"Old case\" ",
    ] {
        assert!(report.contains(expected), "{expected}: {report}");
    }
    assert_eq!(drill.send_requests(&node, &report).await, 3, "{report}");
    drill.set_policies(&counsel).await;
    let out = drill.recheck();
    let report = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success(), "{report}");
    assert!(report.ends_with("\nnothing to do\n"), "{report}");
    drop(node);

    // Resumed: only what nothing keeps is purged.
    let cluster = &mut drill.office.cluster;
    cluster.set("RUSTDRIVE_RETENTION__PAUSED", "false");
    let node = cluster.start("api,worker").await;
    let (member, counsel) = (
        drill.office.member_on(&node),
        drill.office.counsel_on(&node),
    );
    assert_gone(&member, files.rubbish).await;
    first_passes(&node, &["trash.purge", "versions.prune", "blob.gc"]).await;
    assert_all_here(&member, &files.trashed()[..4]).await;
    assert_held(&member, &files).await;
    let holds = counsel
        .list_legal_holds(&ListHoldsQuery::default())
        .await
        .unwrap();
    assert_eq!(holds.holds.len(), 2, "{holds:?}");
    let page = PageQuery::default();
    let targets = counsel.list_legal_hold_targets(holds.holds[0].id, &page);
    assert_eq!(targets.await.unwrap().targets.len(), 2);
}

/// The held files cannot be deleted for good, and read as they did before the disaster.
async fn assert_held(member: &Client, files: &Files) {
    for file in [files.evidence, files.added, files.matter, files.contract] {
        let refused = member.delete_file(file).await.unwrap_err();
        assert_eq!(refused.code(), Some(ErrorCode::Retained), "{refused}");
    }
    let old = versions(member, files.contract).await[0].id;
    let refused = member.delete_version(files.contract, old).await;
    assert_eq!(refused.unwrap_err().code(), Some(ErrorCode::Retained));
    assert_eq!(contents(member, files.contract).await, ["draft", "signed"]);
    for (file, text) in [
        (files.evidence, "evidence"),
        (files.added, "added"),
        (files.settled, "settled"),
        (files.letter, "letter"),
    ] {
        member.restore_file(file).await.unwrap();
        assert_eq!(contents(member, file).await, [text]);
    }
}
