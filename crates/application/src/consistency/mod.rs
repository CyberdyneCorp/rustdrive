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
//! of waiting again. A token for another database (phase 8, T10: a moved tenant's earlier
//! placement) sends every read to the primary from the start ([`note_replica_refused`]); the
//! database adapter still counts the first of them as a read the replica could not serve
//! ([`take_refused_read`]), as it counts a read that waited in vain.
//!
//! A request that wrote nothing but answered with primary state the client acts on (the change
//! feed: a client reloads a listing when a change arrives) calls [`note_primary_read`], so its
//! response carries a token too, and the reload sees at least what the feed showed.
//!
//! [`UnitOfWork::begin_read`]: crate::UnitOfWork::begin_read

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::uow::ReadConsistency;

struct RequestScope {
    read: ReadConsistency,
    committed: AtomicBool,
    replica_skipped: AtomicBool,
    /// The replica was refused before any read, and no read has been counted for it yet.
    refused_uncounted: AtomicBool,
    primary_read: AtomicBool,
}

tokio::task_local! {
    static REQUEST: RequestScope;
}

/// What a request scope saw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopeOutcome {
    /// A transaction committed while the scope ran.
    pub committed: bool,
    /// The request answered with primary state its client may act on ([`note_primary_read`]).
    pub primary_read: bool,
}

impl ScopeOutcome {
    /// Whether the response needs a consistency token: its request wrote, or showed primary
    /// state.
    pub fn needs_token(self) -> bool {
        self.committed || self.primary_read
    }
}

/// Runs `request` with reads at `read`. Work `request` spawns onto other tasks is outside the
/// scope and reads the primary.
pub async fn scope<F: Future>(read: ReadConsistency, request: F) -> (F::Output, ScopeOutcome) {
    let state = RequestScope {
        read,
        committed: AtomicBool::new(false),
        replica_skipped: AtomicBool::new(false),
        refused_uncounted: AtomicBool::new(false),
        primary_read: AtomicBool::new(false),
    };
    REQUEST
        .scope(state, async {
            let output = request.await;
            let outcome = REQUEST.with(|s| ScopeOutcome {
                committed: s.committed.load(Ordering::Relaxed),
                primary_read: s.primary_read.load(Ordering::Relaxed),
            });
            (output, outcome)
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

/// Records that the current request answers with primary state its client may act on, such as
/// a change-feed page, so the response carries a token (a no-op outside a [`scope`]).
pub fn note_primary_read() {
    let _ = REQUEST.try_with(|s| s.primary_read.store(true, Ordering::Relaxed));
}

/// Records that the replica could not serve a read of the current request: it had not replayed
/// the token within the wait, or it was unreachable (a no-op outside a [`scope`]).
pub fn note_replica_skipped() {
    let _ = REQUEST.try_with(|s| s.replica_skipped.store(true, Ordering::Relaxed));
}

/// Records that the replica cannot serve the current request at all: its token is a position
/// on another database. Every read of the request goes to the primary ([`current`] is
/// [`ReadConsistency::Primary`]), and the first one is a read the replica could not serve
/// ([`take_refused_read`]). A no-op outside a [`scope`].
pub fn note_replica_refused() {
    let _ = REQUEST.try_with(|s| {
        s.replica_skipped.store(true, Ordering::Relaxed);
        s.refused_uncounted.store(true, Ordering::Relaxed);
    });
}

/// Whether the read about to run on the primary is the first since [`note_replica_refused`]:
/// the database adapter counts it with the reads the replica could not serve. True once per
/// refusal; false outside a [`scope`].
pub fn take_refused_read() -> bool {
    REQUEST
        .try_with(|s| s.refused_uncounted.swap(false, Ordering::Relaxed))
        .unwrap_or(false)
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
    async fn a_primary_read_asks_for_a_token_without_changing_later_reads() {
        let (seen, outcome) = scope(ReadConsistency::Eventual, async {
            note_primary_read();
            current()
        })
        .await;
        assert_eq!(seen, ReadConsistency::Eventual);
        assert!(outcome.primary_read && !outcome.committed);
        assert!(outcome.needs_token());
        let ((), outcome) = scope(ReadConsistency::Eventual, async {}).await;
        assert!(!outcome.needs_token());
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
    async fn a_refused_replica_sends_reads_to_the_primary_and_counts_the_first_once() {
        let at = ReadConsistency::AtLeast(WalPosition::new(9));
        let (seen, _) = scope(at, async {
            let before = take_refused_read();
            note_replica_refused();
            (before, current(), take_refused_read(), take_refused_read())
        })
        .await;
        assert_eq!(seen, (false, ReadConsistency::Primary, true, false));
        note_replica_refused();
        assert!(!take_refused_read(), "outside a scope");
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
