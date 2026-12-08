//! The `arweave.reconcile` singleton: archives whose upload or poll job died without its
//! handler finishing are failed and refunded, or polled again.

use std::time::Duration;

use rustdrive_domain::{ArchiveMode, ArchiveState, EventKind, LedgerKind, Winston};

use super::Env;
use crate::ports::Clock;
use crate::ports::job_queue::JobState;
use crate::usecases::arweave::poll;
use crate::usecases::arweave::reconcile::{ArchiveReconcile, GRACE};
use crate::usecases::arweave::upload;

impl Env {
    /// Dead-letters every queued job of `kind` without running it, as the queue does when a
    /// job's lease expires on its last attempt.
    async fn bury(&self, kind: &str) {
        let state = self.world.uow.shared_state();
        let mut state = state.lock().await;
        for job in state.jobs.jobs.values_mut().filter(|j| j.kind == kind) {
            job.state = JobState::Dead;
        }
    }

    async fn reconcile(&self) -> u32 {
        let reconcile = ArchiveReconcile::new(self.ports());
        reconcile.reconcile_batch().await.unwrap()
    }
}

#[tokio::test]
async fn a_pending_archive_whose_upload_job_died_is_failed_and_refunded() {
    let env = Env::new().await;
    let archive = env.archive(ArchiveMode::Full).await;
    assert!(env.balance().await < Winston::new(1_000_000));
    env.bury(upload::KIND).await;

    assert_eq!(env.reconcile().await, 0, "not before the grace period");
    env.world.clock.advance(GRACE + Duration::from_secs(1));
    assert_eq!(env.reconcile().await, 1);

    let failed = env.stored(&archive).await;
    assert_eq!(failed.state, ArchiveState::Failed);
    assert_eq!(failed.failed_reason.as_deref(), Some("upload_failed"));
    assert_eq!(env.balance().await, Winston::new(1_000_000), "refunded");
    let ledger = env.world.uow.state().await.credits.ledger;
    assert_eq!(ledger.last().unwrap().kind, LedgerKind::Refund);
    let events = env.events(EventKind::ArweaveFailed).await;
    assert_eq!(events.len(), 1);
    assert!(events[0].audited);
    assert_eq!(events[0].payload["reason"], "upload_failed");
    assert_eq!(env.world.arweave.items().len(), 0, "nothing was sent");
    assert_eq!(env.reconcile().await, 0, "handled once");
}

#[tokio::test]
async fn an_archive_with_a_live_job_is_left_alone() {
    let env = Env::new().await;
    let archive = env.archive(ArchiveMode::Full).await;
    env.world.clock.advance(GRACE * 3);
    assert_eq!(env.reconcile().await, 0, "its upload is still queued");
    env.run_uploads().await;
    env.world.clock.advance(GRACE * 3);
    assert_eq!(env.reconcile().await, 0, "its poll is still queued");
    assert_eq!(env.stored(&archive).await.state, ArchiveState::Submitted);
    assert_eq!(env.queued(poll::KIND).await.len(), 1);
}

#[tokio::test]
async fn a_submitted_archive_whose_poll_chain_died_is_polled_again() {
    let env = Env::new().await;
    let archive = env.archive(ArchiveMode::Full).await;
    env.run_uploads().await;
    env.bury(poll::KIND).await;
    env.world.clock.advance(GRACE + Duration::from_secs(1));

    assert_eq!(env.reconcile().await, 1);
    let polls = env.queued(poll::KIND).await;
    assert_eq!(polls.len(), 1, "a new poll");
    assert_eq!(polls[0].run_at, env.world.clock.now());
    assert_eq!(env.reconcile().await, 0, "the new poll is live");

    let submission = env.world.arweave.submissions().last().cloned().unwrap();
    env.world.arweave.confirm(&submission, 1);
    env.run_polls().await;
    assert_eq!(env.stored(&archive).await.state, ArchiveState::Confirmed);
    let ledger = env.world.uow.state().await.credits.ledger;
    assert_eq!(ledger.last().unwrap().kind, LedgerKind::Settle);
}

#[tokio::test]
async fn ended_archives_are_never_reconciled() {
    let env = Env::new().await;
    env.archive(ArchiveMode::Full).await;
    env.run_uploads().await;
    let submission = env.world.arweave.submissions().last().cloned().unwrap();
    env.world.arweave.confirm(&submission, 1);
    env.run_polls().await;
    env.world.clock.advance(GRACE * 2);
    assert_eq!(env.reconcile().await, 0);
}
