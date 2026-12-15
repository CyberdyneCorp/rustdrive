//! `rustdrive admin quota ...` and `rustdrive admin usage ...` against a migrated database
//! (quotas task 3.6): a recorded plan and an override apply at once and are audited as
//! `operator:cli`, `status` reads them back, `sync` queues the tenant's sync job, the
//! reconcile prints and corrects drift (nothing with `--dry-run`), snapshots export as CSV,
//! and an unknown organization exits non-zero.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (and `psql`); skipped when unset. No node is started:
//! the tenant's rows are inserted as provisioning writes them.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::process::{Command, Output};

use support::node::{Cluster, TestDatabase};

const ORG: &str = "org-quota";
const TENANT: &str = "00000000-0000-4000-8000-0000000000aa";

/// The rows provisioning writes for a tenant on the fallback plan, reconciled.
const PROVISION: &str = "
INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                     locator_secret_wrapped, object_secret_wrapped)
VALUES ('00000000-0000-4000-8000-0000000000aa', 'org-quota', 'Org', 'qa', 'k', '\\x00',
        '\\x00', '\\x00');
INSERT INTO tenant_quotas (tenant_id, plan, plan_status, plan_limit_bytes)
VALUES ('00000000-0000-4000-8000-0000000000aa', 'free', 'fallback', 1000);
INSERT INTO tenant_usage (tenant_id, logical_bytes, peak_bytes, reconciled_at)
VALUES ('00000000-0000-4000-8000-0000000000aa', 0, 0, now());";

fn psql(url: &str, sql: &str) -> String {
    let out = Command::new("psql")
        .args([url, "-v", "ON_ERROR_STOP=1", "-tA", "-c", sql])
        .output()
        .expect("psql is needed");
    assert!(
        out.status.success(),
        "{sql}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn ok(out: &Output) -> String {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn cluster(admin_url: &str, dir: &std::path::Path) -> Cluster {
    let mut cluster =
        Cluster::without_object_store(TestDatabase::new(admin_url), "http://127.0.0.1:1", dir);
    cluster.set("RUSTDRIVE_QUOTAS__PLANS__FREE__STORAGE_BYTES", "1000");
    cluster.set("RUSTDRIVE_QUOTAS__PLANS__PRO__STORAGE_BYTES", "5000");
    cluster
}

#[test]
fn operators_record_plans_and_overrides_audited_as_the_operator() {
    let Ok(admin_url) = std::env::var("RUSTDRIVE_TEST_DATABASE_URL") else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is unset");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let cluster = cluster(&admin_url, dir.path());
    let url = cluster.database_url().to_owned();

    for args in [
        &["admin", "quota", "status", "--tenant", ORG][..],
        &["admin", "quota", "plan", "--tenant", ORG, "--plan", "pro"],
        &["admin", "usage", "reconcile", "--tenant", ORG],
    ] {
        let unknown = cluster.run(args);
        assert!(!unknown.status.success(), "{args:?}: no tenant exists yet");
        let stderr = String::from_utf8_lossy(&unknown.stderr);
        assert!(
            stderr.contains("no tenant for organization"),
            "{args:?}: {stderr}"
        );
    }
    psql(&url, PROVISION);

    let plan = cluster.run(&["admin", "quota", "plan", "--tenant", ORG, "--plan", "pro"]);
    assert_eq!(
        ok(&plan),
        format!("tenant {ORG}: plan pro (operator), limit 5000 bytes\n")
    );
    let set = cluster.run(&[
        "admin", "quota", "override", "--tenant", ORG, "--bytes", "9000", "--reason", "pilot",
    ]);
    assert_eq!(
        ok(&set),
        format!("tenant {ORG}: plan pro (operator), limit 9000 bytes (override: pilot)\n")
    );
    let audited = psql(
        &url,
        &format!(
            "SELECT string_agg(kind || ' ' || actor_id || ' ' || audited, ',' ORDER BY seq)
             FROM events WHERE tenant_id = '{TENANT}'"
        ),
    );
    assert_eq!(
        audited,
        "quota.plan_changed operator:cli true,quota.override_set operator:cli true"
    );
    let reason = psql(
        &url,
        &format!(
            "SELECT payload->>'reason' FROM events
             WHERE tenant_id = '{TENANT}' AND kind = 'quota.override_set'"
        ),
    );
    assert_eq!(reason, "pilot");

    let status = ok(&cluster.run(&["admin", "quota", "status", "--tenant", ORG]));
    for line in [
        "plan                 pro\n",
        "plan status          operator\n",
        "override             9000 bytes (pilot)\n",
        "limit                9000 bytes\n",
        "operator plan        pro, expires never\n",
    ] {
        assert!(status.contains(line), "{line:?} in\n{status}");
    }
    let clear = cluster.run(&[
        "admin", "quota", "override", "--tenant", ORG, "--clear", "--reason", "done",
    ]);
    assert_eq!(
        ok(&clear),
        format!("tenant {ORG}: plan pro (operator), limit 5000 bytes\n")
    );

    let sync = ok(&cluster.run(&["admin", "quota", "sync", "--tenant", ORG]));
    assert!(sync.starts_with("queued plan sync "), "{sync}");
    let queued = psql(
        &url,
        &format!("SELECT kind || ' ' || state FROM jobs WHERE tenant_id = '{TENANT}'"),
    );
    assert_eq!(queued, "quotas.plan_sync_tenant queued");
}

#[test]
fn the_reconcile_prints_its_drift_and_snapshots_export_as_csv() {
    let Ok(admin_url) = std::env::var("RUSTDRIVE_TEST_DATABASE_URL") else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is unset");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let cluster = cluster(&admin_url, dir.path());
    let url = cluster.database_url().to_owned();
    psql(&url, PROVISION);
    // 40 bytes counted that no version backs.
    psql(
        &url,
        &format!(
            "UPDATE tenant_usage SET logical_bytes = 40 WHERE tenant_id = '{TENANT}';
             INSERT INTO user_usage (tenant_id, subject_id, logical_bytes)
             VALUES ('{TENANT}', 'alice', 40);"
        ),
    );
    let counted = || {
        psql(
            &url,
            &format!("SELECT logical_bytes FROM tenant_usage WHERE tenant_id = '{TENANT}'"),
        )
    };

    let dry = cluster.run(&["admin", "usage", "reconcile", "--tenant", ORG, "--dry-run"]);
    let expected = format!(
        "tenant {ORG}: logical -40 bytes, reserved 0 bytes\n\
         user alice: logical -40 bytes, reserved 0 bytes\n"
    );
    assert_eq!(ok(&dry), format!("{expected}dry run: nothing changed\n"));
    assert_eq!(counted(), "40");
    let fix = cluster.run(&["admin", "usage", "reconcile", "--tenant", ORG]);
    assert_eq!(ok(&fix), format!("{expected}corrected\n"));
    assert_eq!(counted(), "0");
    let corrected = psql(
        &url,
        &format!(
            "SELECT count(*) FROM events WHERE tenant_id = '{TENANT}' AND kind = 'usage.corrected'"
        ),
    );
    assert_eq!(corrected, "1");

    psql(
        &url,
        &format!(
            "INSERT INTO usage_snapshots (tenant_id, day, logical_bytes, peak_bytes,
                                          reserved_bytes, physical_bytes, versions, plan,
                                          limit_bytes, taken_at)
             VALUES ('{TENANT}', '2026-11-30', 70, 80, 5, 60, 3, 'pro', 5000,
                     '2026-12-01T03:00:00Z'),
                    ('{TENANT}', '2026-12-01', 71, 71, 0, 60, 3, 'pro', 5000,
                     '2026-12-02T00:10:00Z'),
                    ('{TENANT}', '2026-10-01', 1, 1, 0, 1, 1, NULL, NULL,
                     '2026-10-02T00:10:00Z')"
        ),
    );
    let csv = cluster.run(&[
        "admin",
        "usage",
        "snapshots",
        "--all",
        "--from",
        "2026-11-01",
        "--to",
        "2026-12-31",
        "--csv",
    ]);
    assert_eq!(
        ok(&csv),
        "organization,day,logical_bytes,peak_bytes,reserved_bytes,physical_bytes,versions,\
         plan,limit_bytes,taken_at\n\
         org-quota,2026-11-30,70,80,5,60,3,pro,5000,2026-12-01T03:00:00Z\n\
         org-quota,2026-12-01,71,71,0,60,3,pro,5000,2026-12-02T00:10:00Z\n"
    );
    let one = cluster.run(&[
        "admin",
        "usage",
        "snapshots",
        "--tenant",
        ORG,
        "--from",
        "2026-10-01",
        "--to",
        "2026-10-01",
    ]);
    assert!(
        ok(&one).starts_with("org-quota 2026-10-01  used 1"),
        "{one:?}"
    );
    let unknown = cluster.run(&[
        "admin",
        "usage",
        "snapshots",
        "--tenant",
        "org-nobody",
        "--from",
        "2026-10-01",
        "--to",
        "2026-10-01",
    ]);
    assert!(!unknown.status.success());
}
