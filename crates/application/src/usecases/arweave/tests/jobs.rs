//! The `arweave.upload` and `arweave.poll` jobs (tasks 3.3 to 3.6): what is uploaded,
//! confirmation, the window, refunds, shredding and the audit entries.

use std::fmt::Write as _;
use std::time::Duration;

use rustdrive_domain::{ArchiveMode, ArchiveState, EventKind, LedgerKind, Winston};
use sha2::{Digest, Sha256};

use super::{CONTENT, Env, contains};
use crate::error::ErrorCode;
use crate::jobs::JobHandler;
use crate::ports::arweave::{ItemStatus, Submission, Tag};
use crate::publishing::ArweaveSettings;
use crate::usecases::arweave::archive::file_archives;
use crate::usecases::arweave::poll::{self, PollDecision, decide};
use crate::usecases::arweave::upload::{self, UploadJob};
use crate::usecases::keys::{KeyManager, ShredTarget, operator};

fn submission_of(env: &Env) -> Submission {
    env.world.arweave.submissions().last().cloned().unwrap()
}

#[tokio::test]
async fn a_full_archive_uploads_the_stored_ciphertext_tagged_encrypted() {
    let env = Env::new().await;
    let archive = env.archive(ArchiveMode::Full).await;
    env.run_uploads().await;

    let items = env.world.arweave.items();
    assert_eq!(items.len(), 1);
    let item = &items[0];
    for tag in [
        Tag::new("Encrypted", "true"),
        Tag::new("App-Name", "Rustdrive"),
        Tag::new("Content-Type", "application/octet-stream"),
    ] {
        assert!(item.tags.contains(&tag), "{tag:?} in {:?}", item.tags);
    }
    for name in ["Cipher", "Key-Version", "Segment-Size"] {
        assert!(item.tags.iter().any(|t| t.name == name), "{name}");
    }
    let stored = env
        .world
        .blobs
        .keys()
        .into_iter()
        .map(|k| env.world.blobs.object(&k).unwrap());
    let stored: Vec<_> = stored.collect();
    assert!(
        stored.contains(&item.data),
        "the item's data is the stored ciphertext"
    );
    assert!(!contains(&item.data, CONTENT), "no plaintext");

    let submitted = env.stored(&archive).await;
    assert_eq!(submitted.state, ArchiveState::Submitted);
    assert_eq!(submitted.item_id.as_ref(), Some(&item.id));
    assert!(submitted.bundle_tx.is_some());
    let polls = env.queued(poll::KIND).await;
    assert_eq!(polls.len(), 1);
    let interval = time::Duration::try_from(ArweaveSettings::default().poll_interval).unwrap();
    assert_eq!(polls[0].run_at, submitted.submitted_at.unwrap() + interval);
}

#[tokio::test]
async fn an_anchor_holds_only_the_plaintext_digest_and_metadata() {
    let env = Env::new().await;
    env.archive(ArchiveMode::Anchor).await;
    env.run_uploads().await;

    let item = env.world.arweave.items().pop().unwrap();
    assert!(item.tags.contains(&Tag::new("Type", "proof-of-existence")));
    assert!(!item.tags.iter().any(|t| t.name == "Encrypted"));
    let proof: serde_json::Value = serde_json::from_slice(&item.data).unwrap();
    let mut keys: Vec<&str> = proof
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["at", "mimeType", "sha256", "size"]);
    let digest: String = Sha256::digest(CONTENT)
        .iter()
        .fold(String::new(), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        });
    assert_eq!(proof["sha256"], digest);
    assert_eq!(proof["size"], CONTENT.len());
    assert_eq!(proof["mimeType"], "text/plain");
    assert!(!contains(&item.data, CONTENT), "no file bytes");
}

#[tokio::test]
async fn an_upload_job_that_runs_twice_submits_once() {
    let env = Env::new().await;
    env.archive(ArchiveMode::Full).await;
    let job = env.queued(upload::KIND).await.pop().unwrap();
    let handler = UploadJob::new(env.ports());
    handler.run(&job).await.unwrap();
    handler.run(&job).await.unwrap();
    assert_eq!(env.world.arweave.submissions().len(), 1);
}

#[tokio::test]
async fn confirmation_settles_the_reservation_and_writes_the_audited_event() {
    let env = Env::new().await;
    let archive = env.archive(ArchiveMode::Full).await;
    env.run_uploads().await;
    env.run_polls().await;
    assert_eq!(env.stored(&archive).await.state, ArchiveState::Submitted);
    assert_eq!(
        env.queued(poll::KIND).await.len(),
        1,
        "the next poll is queued"
    );

    env.world.arweave.confirm(&submission_of(&env), 3);
    env.run_polls().await;

    let confirmed = env.stored(&archive).await;
    assert_eq!(confirmed.state, ArchiveState::Confirmed);
    assert_eq!(confirmed.confirmations, 3);
    assert_eq!(env.queued(poll::KIND).await.len(), 0, "polling ends");
    let ledger = env.world.uow.state().await.credits.ledger;
    assert_eq!(ledger.last().unwrap().kind, LedgerKind::Settle);
    let spent = Winston::new(1_000_000).checked_sub(archive.cost).unwrap();
    assert_eq!(env.balance().await, spent);
    let events = env.events(EventKind::ArweaveConfirmed).await;
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert!(event.audited);
    assert_eq!(event.node, Some(env.file.node.id));
    assert_eq!(
        event.payload["itemId"],
        confirmed.item_id.unwrap().to_string()
    );
    assert_eq!(
        event.payload["bundleTx"],
        confirmed.bundle_tx.unwrap().to_string()
    );
    assert_eq!(event.payload["cost"], archive.cost.to_string());
}

#[tokio::test]
async fn an_upload_never_confirmed_in_the_window_fails_and_is_refunded() {
    let env = Env::new().await;
    let archive = env.archive(ArchiveMode::Full).await;
    env.run_uploads().await;
    let window = ArweaveSettings::default().confirm_window;
    env.world
        .clock
        .advance(window.checked_sub(Duration::from_secs(1)).unwrap());
    env.run_polls().await;
    assert_eq!(env.stored(&archive).await.state, ArchiveState::Submitted);

    env.world.clock.advance(Duration::from_secs(1));
    env.run_polls().await;

    let failed = env.stored(&archive).await;
    assert_eq!(failed.state, ArchiveState::Failed);
    assert_eq!(failed.failed_reason.as_deref(), Some("not_confirmed"));
    assert_eq!(env.balance().await, Winston::new(1_000_000), "refunded");
    assert_eq!(env.queued(poll::KIND).await.len(), 0);
    let events = env.events(EventKind::ArweaveFailed).await;
    assert_eq!(events.len(), 1);
    assert!(events[0].audited);
    assert_eq!(events[0].payload["reason"], "not_confirmed");
    assert_eq!(events[0].payload["refunded"], true);
}

#[tokio::test]
async fn an_unreachable_gateway_waits_until_the_window_ends() {
    let env = Env::new().await;
    let archive = env.archive(ArchiveMode::Full).await;
    env.run_uploads().await;
    env.world.arweave.go_down();
    env.run_polls().await;
    assert_eq!(env.stored(&archive).await.state, ArchiveState::Submitted);
    assert_eq!(env.queued(poll::KIND).await.len(), 1);

    env.world
        .clock
        .advance(ArweaveSettings::default().confirm_window);
    env.run_polls().await;
    assert_eq!(env.stored(&archive).await.state, ArchiveState::Failed);
}

#[tokio::test]
async fn the_last_failed_upload_attempt_fails_the_archive_and_refunds_it() {
    let env = Env::new().await;
    let archive = env.archive(ArchiveMode::Full).await;
    env.world.arweave.go_down();
    let mut job = env.queued(upload::KIND).await.pop().unwrap();
    let handler = UploadJob::new(env.ports());
    let err = handler.run(&job).await.unwrap_err();
    assert!(err.retryable, "an outage is retried");
    assert_eq!(env.stored(&archive).await.state, ArchiveState::Pending);

    job.attempts = 5;
    job.max_attempts = 5;
    let err = handler.run(&job).await.unwrap_err();
    assert!(!err.retryable);
    let failed = env.stored(&archive).await;
    assert_eq!(failed.state, ArchiveState::Failed);
    assert_eq!(failed.failed_reason.as_deref(), Some("upload_failed"));
    assert_eq!(env.balance().await, Winston::new(1_000_000));
    assert_eq!(env.events(EventKind::ArweaveFailed).await.len(), 1);
}

#[tokio::test]
async fn content_shredded_before_the_upload_is_never_sent_and_is_refunded() {
    let env = Env::new().await;
    let archive = env.archive(ArchiveMode::Full).await;
    shred(&env).await;
    env.run_uploads().await;
    assert_eq!(env.world.arweave.items().len(), 0);
    let failed = env.stored(&archive).await;
    assert_eq!(failed.failed_reason.as_deref(), Some("content_destroyed"));
    assert_eq!(env.balance().await, Winston::new(1_000_000));
}

/// Task 3.5: a confirmed copy of a shredded version reports `shredded` and cannot be archived again.
#[tokio::test]
async fn a_shredded_version_reports_its_archive_shredded() {
    let env = Env::new().await;
    let archive = env.archive(ArchiveMode::Full).await;
    env.run_uploads().await;
    env.world.arweave.confirm(&submission_of(&env), 1);
    env.run_polls().await;
    let (tenant, node) = (env.world.tenant(), env.file.node.id);
    let views = {
        let mut tx = env.world.services.uow.begin().await.unwrap();
        file_archives(&mut *tx, tenant, node).await.unwrap()
    };
    assert_eq!(views.len(), 1);
    assert!(!views[0].shredded);

    shred(&env).await;

    let mut tx = env.world.services.uow.begin().await.unwrap();
    let views = file_archives(&mut *tx, tenant, node).await.unwrap();
    drop(tx);
    assert_eq!(views[0].archive.id, archive.id);
    assert_eq!(views[0].archive.state, ArchiveState::Confirmed);
    assert!(views[0].shredded);
    // The download's 410 is checked over HTTP (`rustdrive-http`'s `arweave` suite): this
    // directory stays outside the decrypting reader (`check_plaintext_boundary.py`).
    let err = env.call(&env.alice, ArchiveMode::Full, None).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::ContentDestroyed);
}

#[tokio::test]
async fn a_shredded_anchor_is_not_reported_shredded() {
    let env = Env::new().await;
    env.archive(ArchiveMode::Anchor).await;
    env.run_uploads().await;
    env.world.arweave.confirm(&submission_of(&env), 1);
    env.run_polls().await;
    shred(&env).await;

    let (tenant, node) = (env.world.tenant(), env.file.node.id);
    let mut tx = env.world.services.uow.begin().await.unwrap();
    let views = file_archives(&mut *tx, tenant, node).await.unwrap();
    assert_eq!(views[0].archive.mode, ArchiveMode::Anchor);
    assert!(!views[0].shredded, "the public proof outlives the key");
}

#[tokio::test]
async fn polls_of_other_submissions_are_refused_until_their_stream_lands() {
    let env = Env::new().await;
    env.archive(ArchiveMode::Full).await;
    env.run_uploads().await;
    let mut job = env.queued(poll::KIND).await.pop().unwrap();
    job.payload["ref"] = "site_snapshot".into();
    let err = poll::PollJob::new(env.ports()).run(&job).await.unwrap_err();
    assert!(!err.retryable);
    job.payload = serde_json::json!({});
    assert!(poll::PollJob::new(env.ports()).run(&job).await.is_err());
}

#[test]
fn decide_confirms_at_the_threshold_and_fails_past_the_window() {
    let settings = ArweaveSettings {
        confirmations: 2,
        ..ArweaveSettings::default()
    };
    let at = time::macros::datetime!(2026-12-06 00:00 UTC);
    let one = Some(ItemStatus::Confirmed { confirmations: 1 });
    let two = Some(ItemStatus::Confirmed { confirmations: 2 });
    let late = at + time::Duration::hours(48);
    assert_eq!(
        decide(one, at, at, &settings).unwrap(),
        PollDecision::Wait(1)
    );
    assert_eq!(
        decide(two, at, late, &settings).unwrap(),
        PollDecision::Confirmed(2)
    );
    // Mined but short of the threshold: already permanent, so it never fails.
    assert_eq!(
        decide(one, at, late, &settings).unwrap(),
        PollDecision::Wait(1)
    );
    let pending = Some(ItemStatus::Pending);
    assert_eq!(
        decide(pending, at, at, &settings).unwrap(),
        PollDecision::Wait(0)
    );
    assert_eq!(
        decide(None, at, at, &settings).unwrap(),
        PollDecision::Wait(0)
    );
    for unmined in [pending, Some(ItemStatus::NotFound), None] {
        assert_eq!(
            decide(unmined, at, late, &settings).unwrap(),
            PollDecision::Failed,
            "{unmined:?}"
        );
    }
}

async fn shred(env: &Env) {
    let keys = KeyManager::from_services(&env.world.services);
    let target = ShredTarget::Blob {
        version: env.file.version.id,
    };
    keys.shred(env.world.tenant(), &operator(), target)
        .await
        .unwrap();
}
