//! `audit verify` end to end (phase 4b task 3.7): an intact chain exits 0, a tampered one exits
//! 6 naming the first bad sequence number, and a member without `drive.admin.audit` exits 4.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod sharing_harness;

use std::sync::Arc;

use rustdrive_application::audit::{AuditWriter, CheckpointPolicy, WriterSettings};
use rustdrive_application::fakes::{FakeSingletonLock, FakeWorld};
use rustdrive_application::ports::Clock as _;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_cli::Exit;
use rustdrive_domain::{Event, EventKind, EventSeq, NewEvent, SubjectId};
use sharing_harness::Harness;

/// The tamper fixture: `entries` chained audit entries in the fakes' tenant, checkpointed.
async fn chain(world: &FakeWorld, entries: i64) {
    for seq in 1..=entries {
        let new = NewEvent::new(
            world.tenant(),
            EventKind::AuthzDenied,
            Some(SubjectId::new("eve")),
        )
        .field("target_kind", "node")
        .field("target", format!("n-{seq}"));
        world
            .audit
            .push_event(Event::stored(EventSeq(seq), world.clock.now(), new));
    }
    let writer = AuditWriter::new(
        world.audit.clone(),
        Arc::new(FakeSingletonLock::default()),
        world.kms.clone(),
        world.clock.clone(),
        WriterSettings {
            batch: 100,
            checkpoints: CheckpointPolicy::default(),
            signing_key: KmsKeyId("audit".into()),
        },
    );
    writer.tick().await.unwrap();
}

async fn an_intact_chain_verifies(h: &Harness) {
    let verified = h.run(&h.admin, &["audit", "verify"]).await;
    assert_eq!(verified.exit, Exit::Success, "{verified:?}");
    assert!(
        verified.out.starts_with("audit chain verified: "),
        "{verified:?}"
    );
    let json = h.run(&h.admin, &["--json", "audit", "verify"]).await;
    assert_eq!(json.json()["ok"], true, "{json:?}");
}

async fn a_member_without_the_audit_permission_gets_exit_4(h: &Harness) {
    let denied = h.run(&h.member, &["audit", "verify"]).await;
    assert_eq!(denied.exit, Exit::Forbidden, "{denied:?}");
    assert_eq!(denied.out, "");
    assert!(denied.err.starts_with("rustdrive: "), "{denied:?}");
}

on_both!(intact, an_intact_chain_verifies);
on_both!(non_admin, a_member_without_the_audit_permission_gets_exit_4);

#[tokio::test]
async fn a_tampered_chain_exits_6_naming_the_first_bad_sequence() {
    let h = Harness::fakes().await;
    let world = h.world.as_ref().unwrap();
    chain(world, 6).await;
    let intact = h.run(&h.admin, &["audit", "verify"]).await;
    assert_eq!(intact.exit, Exit::Success, "{intact:?}");
    assert!(intact.out.contains("6 entries"), "{intact:?}");

    let mut edited = world.audit.entries()[3].clone();
    assert_eq!(edited.seq, 4);
    edited.action = "file.created".into();
    world.audit.tamper(edited);

    let failed = h.run(&h.admin, &["audit", "verify"]).await;
    assert_eq!(failed.exit, Exit::VerificationFailed, "{failed:?}");
    assert!(failed.out.starts_with("audit chain FAILED"), "{failed:?}");
    assert!(
        failed
            .err
            .starts_with("rustdrive: audit chain verification failed at seq 4"),
        "{failed:?}"
    );

    // Scripts get the report on stdout and the error, with its exit code, on stderr.
    let json = h.run(&h.admin, &["--json", "audit", "verify"]).await;
    assert_eq!(json.exit, Exit::VerificationFailed);
    assert_eq!(json.json()["firstFailedSeq"], 4);
    let error: serde_json::Value = serde_json::from_str(&json.err).unwrap();
    assert_eq!(error["exitCode"], 6);
    assert_eq!(error["title"], "Verification failed");

    // `--from` reaches the server: a range starting after the bad entry checks only the
    // entries from there on, anchored on the entry before, and passes.
    let from = h.run(&h.admin, &["audit", "verify", "--from", "5"]).await;
    assert_eq!(from.exit, Exit::Success, "{from:?}");
    assert!(from.out.contains(" 2 entries"), "{from:?}");
}
