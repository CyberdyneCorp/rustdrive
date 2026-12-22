//! Insights racing the end of their content on PostgreSQL (ai-metadata-pipeline task 3.5, AI10):
//! a blob shred, a tenant shred, a delete followed by blob GC, a withdrawn consent, and a folder
//! made confidential, each before the `ai.process` job sends, while the gateway answers, after
//! its commit, and at the same time. In every order nothing of the insights remains readable, no
//! document's object is left behind, and nothing is sent after the end.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser); skipped otherwise.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod holds_support;
mod moves_support;
mod usage_support;

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use rustdrive_application::ErrorCode;
use rustdrive_application::content::gc::{BlobGc, GcDeps, GcMode, GcSettings, NoHolds};
use rustdrive_application::fakes::FakeModelGateway;
use rustdrive_application::jobs::Finished;
use rustdrive_application::usecases::ai::testing::SlowGateway;
use rustdrive_application::usecases::ai::{read_insights, withdraw_consent};
use rustdrive_application::usecases::keys::{KeyManager, ShredTarget};
use rustdrive_application::usecases::tree::delete_node;
use rustdrive_application::usecases::upload::set_confidential;
use rustdrive_domain::{Node, NodeId, SubjectId};

use holds_support::{Stack, stack};

/// How the right to a file's insights ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    BlobShred,
    TenantShred,
    DeleteAndCollect,
    Withdraw,
    Confidential,
}

const ENDS: [End; 5] = [
    End::BlobShred,
    End::TenantShred,
    End::DeleteAndCollect,
    End::Withdraw,
    End::Confidential,
];

impl End {
    /// What a reader is told once it happened.
    fn code(self) -> ErrorCode {
        match self {
            Self::BlobShred | Self::TenantShred => ErrorCode::ContentDestroyed,
            Self::DeleteAndCollect => ErrorCode::NotFound,
            Self::Withdraw => ErrorCode::AiOff,
            Self::Confidential => ErrorCode::NoInsights,
        }
    }
}

/// A scanned letter of alice's in a folder of its own, its insights asked for.
async fn letter(s: &Stack, round: usize) -> (NodeId, Node) {
    let folder = s.folder(s.root, &format!("letters-{round}")).await;
    let scan = b"\x89PNG\r\n\x1a\n a scan, as far as the fake decoder cares";
    let file = s.upload(folder, "scan.png", scan).await.unwrap();
    (folder, file)
}

/// What ends the insights of `file`, as a future that owns what it needs.
fn ending(s: &Stack, (folder, file): &(NodeId, Node), end: End) -> BoxFuture<'static, ()> {
    let (services, clock, folder) = (s.services.clone(), s.clock.clone(), *folder);
    let (tenant, alice, admin) = (s.tenant(), s.alice.clone(), s.ai_admin());
    let (node, version) = (file.id, file.current_version.unwrap());
    let shred = |target| {
        let manager = KeyManager::from_services(&s.services);
        async move {
            let keys = SubjectId::new("keys");
            manager.shred(tenant, &keys, target).await.unwrap();
        }
    };
    match end {
        End::BlobShred => Box::pin(shred(ShredTarget::Blob { version })),
        End::TenantShred => Box::pin(shred(ShredTarget::Tenant { confirm: tenant })),
        End::DeleteAndCollect => Box::pin(async move {
            delete_node(&services, &alice, node).await.unwrap();
            clock.advance(Duration::from_hours(24 * 30));
            let gc = BlobGc::new(GcDeps {
                uow: services.uow.clone(),
                store: services.blobs.clone(),
                clock: services.clock.clone(),
                holds: Arc::new(NoHolds),
                settings: GcSettings {
                    mode: GcMode::Enforce,
                    ..GcSettings::default()
                },
            });
            gc.run_once().await.unwrap();
        }),
        End::Withdraw => Box::pin(async move {
            withdraw_consent(&services, &admin).await.unwrap();
        }),
        End::Confidential => Box::pin(async move {
            let set = set_confidential(&services, &alice, folder, true);
            set.await.unwrap();
        }),
    }
}

/// Nobody reads the insights any more, at once; and after the next `ai.sweep`, which finishes a
/// withdrawal and drops what no eligible file holds, nothing of them is readable by any means.
async fn assert_ended(s: &Stack, file: &Node, end: End, what: &str) {
    let read = read_insights(&s.services, &s.alice, file.id).await;
    let err = read.expect_err("nothing to read");
    assert_eq!(err.code(), end.code(), "{end:?} {what}");
    s.sweep_insights().await;
    s.assert_nothing_derived(&format!("{end:?} {what}")).await;
    s.assert_counted(&format!("{end:?} {what}")).await;
    if end != End::TenantShred {
        assert_eq!(s.insights().await, 0, "{end:?} {what}: no record");
    }
}

#[tokio::test]
async fn an_end_before_the_job_sends_nothing() {
    for end in ENDS {
        let Some(s) = stack().await else { return };
        let letter = letter(&s, 0).await;
        s.ask_insights(letter.1.id).await;
        ending(&s, &letter, end).await;
        let gateway = Arc::new(FakeModelGateway::default());
        assert_eq!(s.run_ai(gateway.clone()).await, [Finished::Succeeded]);
        assert_eq!(gateway.requests().len(), 0, "{end:?}: nothing sent");
        assert_eq!(s.insights().await, 0, "{end:?}: nothing recorded");
        assert_ended(&s, &letter.1, end, "before").await;
    }
}

/// During the first of two answers, then during the last: the next request is not sent, and what
/// came back is not stored.
#[tokio::test]
async fn an_end_while_the_gateway_answers_stores_nothing() {
    for end in ENDS {
        for answer in [0, 1] {
            let Some(s) = stack().await else { return };
            let letter = letter(&s, 0).await;
            s.ask_insights(letter.1.id).await;
            let gateway = SlowGateway::new(answer, ending(&s, &letter, end));
            let sent = gateway.inner.clone();
            let what = format!("during answer {answer}");
            let finished = s.run_ai(Arc::new(gateway)).await;
            assert_eq!(finished, [Finished::Succeeded], "{end:?} {what}");
            assert_eq!(sent.requests().len(), answer + 1, "{end:?} {what}");
            assert_eq!(s.insights().await, 0, "{end:?} {what}: nothing recorded");
            assert_ended(&s, &letter.1, end, &what).await;
        }
    }
}

#[tokio::test]
async fn an_end_after_the_commit_makes_the_document_unreadable() {
    for end in ENDS {
        let Some(s) = stack().await else { return };
        let letter = letter(&s, 0).await;
        let document = s.make_insights(letter.1.id).await;
        assert!(s.readable(document).await);
        ending(&s, &letter, end).await;
        assert_ended(&s, &letter.1, end, "after").await;
        assert!(!s.readable(document).await, "{end:?}");
    }
}

/// The job and the end run at the same time, many times over: whichever commits first, the
/// other sees it (the job's commit locks the consent, the source's row and the KEK's). A
/// collection moves the clock of every round, so it has its fixed orders above only.
#[tokio::test]
async fn an_end_at_the_same_time_leaves_nothing_readable() {
    for end in [
        End::BlobShred,
        End::TenantShred,
        End::Withdraw,
        End::Confidential,
    ] {
        let Some(s) = stack().await else { return };
        let s = Arc::new(s);
        for round in 0..8 {
            if end == End::TenantShred && round > 0 {
                // Its keys are gone: one round per organization.
                break;
            }
            let letter = letter(&s, round).await;
            s.ask_insights(letter.1.id).await;
            let job = {
                let s = s.clone();
                tokio::spawn(async move { s.run_ai(Arc::new(FakeModelGateway::default())).await })
            };
            // A different start each round, so the end lands at different points of the job.
            tokio::time::sleep(Duration::from_millis(5 * round as u64)).await;
            ending(&s, &letter, end).await;
            let finished = job.await.unwrap();
            assert!(
                matches!(finished[..], [Finished::Succeeded | Finished::Retrying(_)]),
                "{end:?} round {round}: {finished:?}"
            );
            assert_ended(&s, &letter.1, end, &format!("round {round}")).await;
        }
    }
}
