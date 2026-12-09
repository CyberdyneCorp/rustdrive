//! The read consistency of the request being served (phase 7, decision S7).
//!
//! The API's consistency layer runs each request inside [`scope`]: a `GET` or `HEAD` with an
//! `X-Rustdrive-Consistency` token reads [`ReadConsistency::AtLeast`] that position, one without
//! a token reads [`ReadConsistency::Eventual`], and every other method reads the primary. The
//! listing and metadata use cases pass [`current`] to [`UnitOfWork::begin_read`]. Outside a
//! scope (S3, WebDAV, MCP, jobs, tests) [`current`] is [`ReadConsistency::Primary`], so those
//! callers keep read-your-writes without a token.
//!
//! The scope also notes whether the request committed a transaction ([`note_commit`], called by
//! the database adapter). The rest of that request then reads the primary, and the layer stamps
//! a token on every response that wrote, whatever its method: a `GET` that provisions a tenant
//! included. Once the replica could not serve a read ([`note_replica_skipped`]: behind the token
//! after the wait, or unreachable), the request's later reads go straight to the primary instead
//! of waiting again.
//!
//! [`UnitOfWork::begin_read`]: crate::UnitOfWork::begin_read

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::uow::ReadConsistency;

struct RequestScope {
    read: ReadConsistency,
    committed: AtomicBool,
    replica_skipped: AtomicBool,
}

tokio::task_local! {
    static REQUEST: RequestScope;
}

/// What a request scope saw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopeOutcome {
    /// A transaction committed while the scope ran.
    pub committed: bool,
}

/// Runs `request` with reads at `read`. Work `request` spawns onto other tasks is outside the
/// scope and reads the primary.
pub async fn scope<F: Future>(read: ReadConsistency, request: F) -> (F::Output, ScopeOutcome) {
    let state = RequestScope {
        read,
        committed: AtomicBool::new(false),
        replica_skipped: AtomicBool::new(false),
    };
    REQUEST
        .scope(state, async {
            let output = request.await;
            let committed = REQUEST.with(|s| s.committed.load(Ordering::Relaxed));
            (output, ScopeOutcome { committed })
        })
        .await
}

/// The consistency reads of the current request may use: [`ReadConsistency::Primary`] outside
/// a [`scope`], once the request has committed a transaction (it reads its own writes), and
/// once the replica could not serve one of its reads.
pub fn current() -> ReadConsistency {
    REQUEST
        .try_with(|s| {
            let primary_only =
                s.committed.load(Ordering::Relaxed) || s.replica_skipped.load(Ordering::Relaxed);
            if primary_only {
                ReadConsistency::Primary
            } else {
                s.read
            }
        })
        .unwrap_or(ReadConsistency::Primary)
}

/// Records that the current request committed a transaction (a no-op outside a [`scope`]).
pub fn note_commit() {
    let _ = REQUEST.try_with(|s| s.committed.store(true, Ordering::Relaxed));
}

/// Records that the replica could not serve a read of the current request: it had not replayed
/// the token within the wait, or it was unreachable (a no-op outside a [`scope`]).
pub fn note_replica_skipped() {
    let _ = REQUEST.try_with(|s| s.replica_skipped.store(true, Ordering::Relaxed));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uow::WalPosition;

    #[tokio::test]
    async fn outside_a_scope_reads_use_the_primary_and_commits_are_ignored() {
        note_commit();
        assert_eq!(current(), ReadConsistency::Primary);
    }

    #[tokio::test]
    async fn a_scope_sets_the_consistency_and_reports_commits() {
        let at = ReadConsistency::AtLeast(WalPosition::new(9));
        let (seen, outcome) = scope(at, async { current() }).await;
        assert_eq!((seen, outcome.committed), (at, false));

        let (seen, outcome) = scope(ReadConsistency::Eventual, async {
            let before = current();
            note_commit();
            (before, current())
        })
        .await;
        // After its own commit, a request reads the primary.
        assert_eq!(seen, (ReadConsistency::Eventual, ReadConsistency::Primary));
        assert!(outcome.committed);
        assert_eq!(current(), ReadConsistency::Primary);
    }

    #[tokio::test]
    async fn after_the_replica_was_skipped_the_request_reads_the_primary() {
        let at = ReadConsistency::AtLeast(WalPosition::new(9));
        let (seen, outcome) = scope(at, async {
            note_replica_skipped();
            current()
        })
        .await;
        assert_eq!(seen, ReadConsistency::Primary);
        assert!(!outcome.committed);
    }

    #[tokio::test]
    async fn spawned_work_is_outside_the_scope() {
        let (seen, outcome) = scope(ReadConsistency::Eventual, async {
            tokio::spawn(async {
                note_commit();
                current()
            })
            .await
            .unwrap()
        })
        .await;
        assert_eq!(seen, ReadConsistency::Primary);
        assert!(!outcome.committed);
    }
}

#[cfg(test)]
mod routing_tests;
