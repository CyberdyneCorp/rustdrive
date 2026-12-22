//! Insights racing the end of their content on PostgreSQL (ai-metadata-pipeline task 3.5, AI10):
//! a blob shred, a tenant shred, a delete followed by blob GC, a withdrawn consent, and a folder
//! made confidential, each before the `ai.process` job sends, while the gateway answers, after
//! its commit, and at the same time. In every order nothing of the insights remains readable, no
//! document's object is left behind, and nothing is sent after the end.
//!
//! And a person deleting insights while a job for them is queued, ends, or is queued by the sweep
//! (task 4.1): either the deletion is refused and changes nothing, or nothing is left.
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
use rustdrive_application::ports::model_gateway::GatewayError;
use rustdrive_application::usecases::ai::testing::SlowGateway;
use rustdrive_application::usecases::ai::{
    Asked, InsightsAnswer, WAIT_FOR_GATEWAY, delete_insights, read_insights, request_insights,
    withdraw_consent,
};
use rustdrive_application::usecases::keys::{KeyManager, ShredTarget};
use rustdrive_application::usecases::tree::delete_node;
use rustdrive_application::usecases::upload::set_confidential;
use rustdrive_domain::{InsightRequest, JobId, KekVersion, Node, NodeId, SubjectId};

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

/// Alice deletes the insights of `file`, in a task of its own.
fn deleting(s: &Stack, file: NodeId) -> tokio::task::JoinHandle<Result<(), ErrorCode>> {
    let (services, alice) = (s.services.clone(), s.alice.clone());
    tokio::spawn(async move {
        let deleted = delete_insights(&services, &alice, file).await;
        deleted.map(drop).map_err(|err| err.code())
    })
}

async fn jobs_left(s: &Stack) -> i64 {
    s.number(
        "SELECT count(*) FROM jobs WHERE kind = 'ai.process' AND state IN ('queued', 'running')",
    )
    .await
}

/// A deletion waits for a transaction that queues a job and then sees the job; a request waits
/// for a deletion.
#[tokio::test]
async fn a_deletion_and_a_job_being_queued_wait_for_each_other() {
    let Some(s) = stack().await else { return };
    let (_, file) = letter(&s, 0).await;
    s.make_insights(file.id).await;
    let asked = Asked {
        tenant: s.tenant(),
        source: s.blobs_of(file.id).await[0],
        request: InsightRequest {
            node: file.id,
            version: file.current_version.unwrap(),
            by: SubjectId::new("alice"),
        },
    };
    let kek = KekVersion(1);
    let pause = Duration::from_millis(300);

    let mut queuing = s.services.uow.begin().await.unwrap();
    let insights = queuing.insights();
    let locked = insights.lock_source(asked.tenant, asked.source, kek).await;
    assert!(locked.unwrap());
    let deletion = deleting(&s, file.id);
    tokio::time::sleep(pause).await;
    assert!(!deletion.is_finished(), "waits for the job");
    let id = JobId::from_uuid(s.services.ids.next());
    let job = asked.job(id, s.services.clock.now());
    assert_eq!(queuing.jobs().enqueue(&job).await.unwrap(), id);
    queuing.commit().await.unwrap();
    assert_eq!(deletion.await.unwrap(), Err(ErrorCode::Conflict));
    assert_eq!(s.insights().await, 1);
    s.run_ai(Arc::new(FakeModelGateway::default())).await;

    let mut removing = s.services.uow.begin().await.unwrap();
    let insights = removing.insights();
    let locked = insights.lock_source_for_deletion(asked.tenant, asked.source);
    locked.await.unwrap();
    removing
        .insights()
        .drop_by_source(asked.tenant, &[asked.source])
        .await
        .unwrap();
    let mut storing = s.services.uow.begin().await.unwrap();
    let locked = tokio::spawn(async move {
        let insights = storing.insights();
        insights.lock_source(asked.tenant, asked.source, kek).await
    });
    tokio::time::sleep(pause).await;
    assert!(!locked.is_finished(), "waits for the deletion");
    removing.rollback().await.unwrap();
    assert!(locked.await.unwrap().unwrap());
    let answer = request_insights(&s.services, &s.alice, file.id).await;
    assert!(matches!(answer, Ok(InsightsAnswer::Ready(_))), "{answer:?}");
}

/// The job runs, and somebody deletes at a different point of it each round: refused, and the
/// insights are there afterwards; or done, and nothing is left or comes later.
#[tokio::test]
async fn a_deletion_during_the_job_is_refused_or_leaves_nothing() {
    let Some(s) = stack().await else { return };
    let s = Arc::new(s);
    let mut refused = 0;
    for round in 0..16 {
        let (_, file) = letter(&s, round).await;
        s.ask_insights(file.id).await;
        let job = {
            let s = s.clone();
            tokio::spawn(async move { s.run_ai(Arc::new(FakeModelGateway::default())).await })
        };
        tokio::time::sleep(Duration::from_millis(4 * round as u64)).await;
        let deleted = deleting(&s, file.id).await.unwrap();
        assert_eq!(job.await.unwrap(), [Finished::Succeeded], "round {round}");
        assert_eq!(jobs_left(&s).await, 0);
        let left = match deleted {
            Ok(()) => 0,
            Err(ErrorCode::Conflict) => 1,
            Err(other) => panic!("round {round}: {other:?}"),
        };
        refused += left;
        assert_eq!(s.insights().await, left, "round {round}");
        s.assert_counted(&format!("round {round}")).await;
        if left == 1 {
            assert_eq!(deleting(&s, file.id).await.unwrap(), Ok(()));
        }
    }
    assert!(refused > 0, "the first rounds delete before the job ends");
}

/// The sweep queues a waiting file while somebody deletes it: the deletion is refused and the
/// file is sent, or it is done and the file is not sent again.
#[tokio::test]
async fn a_deletion_during_the_sweep_is_refused_or_nothing_is_sent() {
    let Some(s) = stack().await else { return };
    let s = Arc::new(s);
    for round in 0..16 {
        let (_, file) = letter(&s, round).await;
        s.ask_insights(file.id).await;
        let down = Arc::new(FakeModelGateway::default());
        down.script(Err(GatewayError::Unreachable));
        assert_eq!(s.run_ai(down).await, [Finished::Succeeded]);
        s.clock.advance(WAIT_FOR_GATEWAY);
        let sweep = {
            let s = s.clone();
            tokio::spawn(async move { s.sweep_insights().await })
        };
        tokio::time::sleep(Duration::from_millis(2 * round as u64)).await;
        let deleted = deleting(&s, file.id).await.unwrap();
        sweep.await.unwrap();
        let left = match deleted {
            Ok(()) => 0,
            Err(ErrorCode::Conflict) => 1,
            Err(other) => panic!("round {round}: {other:?}"),
        };
        assert_eq!(jobs_left(&s).await, left, "round {round}");
        assert_eq!(s.insights().await, left, "round {round}");
        let gateway = Arc::new(FakeModelGateway::default());
        s.run_ai(gateway.clone()).await;
        assert_eq!(gateway.requests().is_empty(), left == 0, "round {round}");
        if left == 1 {
            assert_eq!(deleting(&s, file.id).await.unwrap(), Ok(()));
        }
    }
}
