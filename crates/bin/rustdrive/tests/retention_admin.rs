//! `rustdrive admin retention status|recheck` and `rustdrive admin hold list` against a migrated
//! database (retention task 4.5): the status shows the pause and the holds; a hold that an audit
//! export names and the database lacks, as after a restore to a point before it, is reported
//! with the request that places it and exits 1, until it is there again.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (and `psql`); skipped when unset. No node is started:
//! the rows are inserted as provisioning and the hold use cases write them.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::path::Path;
use std::process::{Command, Output};

use support::node::{Cluster, TestDatabase};

const ORG: &str = "org-held";
const TENANT: &str = "00000000-0000-4000-8000-0000000000ab";
const HOLD: &str = "00000000-0000-4000-8000-0000000000c1";
const OLD_HOLD: &str = "00000000-0000-4000-8000-0000000000c2";
/// The same hold, placed again after the restore: a new hold gets a new ID.
const AGAIN: &str = "00000000-0000-4000-8000-0000000000c3";
/// A folder created after the restore point.
const LATER: &str = "00000000-0000-4000-8000-0000000000d1";

/// The tenant, the user alice, and a hold lifted before the export's end.
fn provision() -> String {
    format!(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ('{TENANT}', '{ORG}', 'Org', 'ra', 'k', '\\x00', '\\x00', '\\x00');
         INSERT INTO tenant_users (tenant_id, subject_id) VALUES ('{TENANT}', 'alice');
         INSERT INTO legal_holds (tenant_id, id, name, reason, placed_by)
         VALUES ('{TENANT}', '{OLD_HOLD}', 'Old case', 'tax audit', 'counsel');
         INSERT INTO legal_hold_targets (tenant_id, hold_id, kind, subject_id, added_by)
         VALUES ('{TENANT}', '{OLD_HOLD}', 'user', 'alice', 'counsel');
         UPDATE legal_holds SET released_by = 'counsel', released_at = now(),
                                release_reason = 'closed'
         WHERE id = '{OLD_HOLD}';"
    )
}

fn psql(url: &str, sql: &str) {
    let out = Command::new("psql")
        .args([url, "-v", "ON_ERROR_STOP=1", "-tA", "-c", sql])
        .output()
        .expect("psql is needed");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{sql}: {stderr}");
}

fn ok(out: &Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    String::from_utf8(out.stdout.clone()).unwrap()
}

/// What the command printed and why it failed.
fn failed(out: &Output) -> (String, String) {
    assert_eq!(out.status.code(), Some(1));
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (text(&out.stdout), text(&out.stderr))
}

/// An export of two entries: an entry, and the placing of [`HOLD`] as `action`.
fn export(path: &Path, action: &str) {
    let (zero, first, second) = ("00".repeat(32), "0a".repeat(32), "0b".repeat(32));
    let targets = format!(r#"[{{"kind":"user","id":"alice"}},{{"kind":"folder","id":"{LATER}"}}]"#);
    let lines = format!(
        r#"{{"seq":1,"prevHash":"{zero}","entryHash":"{first}","actor":null,"action":"tenant.created","target":null,"payload":{{}},"at":"2026-12-01T08:00:00Z"}}
{{"seq":2,"prevHash":"{first}","entryHash":"{second}","actor":"counsel","action":"{action}","target":null,"payload":{{"hold":"{HOLD}","name":"Case 7","reason":"litigation","targets":{targets}}},"at":"2026-12-02T09:30:00Z"}}
"#
    );
    std::fs::write(path, lines).unwrap();
}

/// A migrated database and a place for the export. `None` without a database to test on.
struct Env {
    cluster: Cluster,
    url: String,
    dir: tempfile::TempDir,
}

const LIST: [&str; 5] = ["admin", "hold", "list", "--tenant", ORG];

impl Env {
    fn new() -> Option<Self> {
        let Ok(admin_url) = std::env::var("RUSTDRIVE_TEST_DATABASE_URL") else {
            eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is unset");
            return None;
        };
        let dir = tempfile::tempdir().unwrap();
        let db = TestDatabase::new(&admin_url);
        let cluster = Cluster::without_object_store(db, "http://127.0.0.1:1", dir.path());
        let url = cluster.database_url().to_owned();
        Some(Self { cluster, url, dir })
    }

    fn status(&self) -> String {
        ok(&self.cluster.run(&["admin", "retention", "status"]))
    }

    /// Runs the recheck with an export in which [`HOLD`] was placed as `action`.
    fn recheck(&self, action: &str) -> Output {
        let path = self.dir.path().join("audit.jsonl");
        export(&path, action);
        let file = path.to_str().unwrap();
        let command = ["admin", "retention", "recheck", "--tenant", ORG];
        self.cluster
            .run(&[&command[..], &["--audit-export", file]].concat())
    }

    /// Places the lost hold again, on what is left of its targets.
    fn place_again(&self) {
        psql(
            &self.url,
            &format!(
                "INSERT INTO legal_holds (tenant_id, id, name, reason, placed_by)
                 VALUES ('{TENANT}', '{AGAIN}', 'Case 7', 'litigation', 'counsel');
                 INSERT INTO legal_hold_targets (tenant_id, hold_id, kind, subject_id, added_by)
                 VALUES ('{TENANT}', '{AGAIN}', 'user', 'alice', 'counsel');"
            ),
        );
    }
}

#[test]
fn operators_read_the_status_and_the_holds() {
    let Some(mut env) = Env::new() else {
        return;
    };
    let (_, stderr) = failed(&env.cluster.run(&LIST));
    assert!(stderr.contains("no tenant for organization"), "{stderr}");
    psql(&env.url, &provision());

    let running = env.status();
    let expected = "shard s0: automatic deletion runs, database time ";
    assert!(running.starts_with(expected), "{running}");
    assert!(running.ends_with(" 0 active legal holds\n"), "{running}");
    let none = format!("tenant {ORG}: no legal holds\n");
    assert_eq!(ok(&env.cluster.run(&LIST)), none);
    let all = ok(&env.cluster.run(&[&LIST[..], &["--all"]].concat()));
    let old = format!("{OLD_HOLD}  \"Old case\"  lifted ");
    assert!(all.starts_with(&old), "{all}");

    env.place_again();
    let active = ok(&env.cluster.run(&LIST));
    let case = format!("{AGAIN}  \"Case 7\"  active\n");
    assert!(active.starts_with(&case), "{active}");
    assert!(active.contains("1 targets and 0 added by"), "{active}");
    env.cluster.set("RUSTDRIVE_RETENTION__PAUSED", "true");
    let paused = env.status();
    assert!(paused.contains(" stopped (paused),"), "{paused}");
    assert!(paused.ends_with(" 1 active legal holds\n"), "{paused}");
}

#[test]
fn a_recheck_reports_a_hold_the_database_lost_until_it_is_placed_again() {
    let Some(env) = Env::new() else {
        return;
    };
    let placed = "legal_hold.placed";
    let (_, stderr) = failed(&env.recheck(placed));
    assert!(stderr.contains("no tenant for organization"), "{stderr}");
    psql(&env.url, &provision());

    let (report, stderr) = failed(&env.recheck(placed));
    assert!(stderr.contains("1 legal holds differ"), "{stderr}");
    let body = r#"{"name":"Case 7","reason":"litigation","targets":[{"user":"alice"}]}"#;
    assert_eq!(
        report,
        format!(
            "tenant {ORG}: audit export entries 1 to 2, until 2026-12-02T09:30:00Z\n\
             \n\
             place again: \"Case 7\" {HOLD}, 2026-12-02T09:30:00Z by counsel\n\
             \x20 user alice\n\
             \x20 folder {LATER} (not in this database)\n\
             \x20 POST /v1/admin/legal-holds {body}\n"
        )
    );
    let (_, stderr) = failed(&env.recheck("restricted"));
    assert!(stderr.contains("drive.admin.legal_hold"), "{stderr}");

    env.place_again();
    let report = ok(&env.recheck(placed));
    let replaced = "placed again already: \"Case 7\"";
    assert!(report.contains(replaced), "{report}");
    assert!(report.ends_with("\nnothing to do\n"), "{report}");
}
