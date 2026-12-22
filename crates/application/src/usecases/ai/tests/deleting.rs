//! Deleting insights while they are being made (task 4.1): refused, and nothing changes; and
//! nothing deleted comes back through `ai.sweep`.

use rustdrive_domain::InsightRequest;

use super::testing::SlowGateway;
use super::*;

impl Env {
    async fn delete(&self, node: NodeId) -> Result<PurgeReport, AppError> {
        delete_insights(self.s(), &self.world.ctx("alice"), node).await
    }

    /// A file whose wait for the gateway is over, and what `ai.sweep` listed of it.
    async fn waiting_file(&self) -> (Node, Asked) {
        let file = self.upload("a.txt", TEXT).await;
        self.gateway.script(Err(GatewayError::Unreachable));
        self.queue(file.id).await;
        assert_eq!(self.run_due().await, [Finished::Succeeded]);
        self.advance(WAIT_FOR_GATEWAY);
        let record = self.records().await.remove(0);
        let request = InsightRequest {
            node: file.id,
            version: file.current_version.unwrap(),
            by: SubjectId::new("alice"),
        };
        let asked = Asked {
            tenant: record.tenant,
            source: record.source,
            request,
        };
        (file, asked)
    }
}

#[tokio::test]
async fn insights_of_a_queued_job_are_not_deleted() {
    let env = env().await;
    let file = env.upload("a.txt", TEXT).await;
    env.queue(file.id).await;
    assert_eq!(code(env.delete(file.id).await), ErrorCode::Conflict);
    assert_eq!(env.jobs().await.len(), 1, "the job stays");
    assert_eq!(env.run_due().await, [Finished::Succeeded]);
    assert_eq!(env.view(file.id).await.summary, "A file.");
    assert_eq!(env.events(EventKind::AiPurged).await.len(), 0);
    assert_eq!(env.delete(file.id).await.unwrap().documents, 1);
}

/// The job sent its request and waits for the answer.
#[tokio::test]
async fn insights_of_a_running_job_are_not_deleted() {
    let env = env().await;
    let file = env.upload("a.txt", TEXT).await;
    env.queue(file.id).await;
    let (services, ctx) = (env.s().clone(), env.world.ctx("alice"));
    let meanwhile = Box::pin(async move {
        let deleted = delete_insights(&services, &ctx, file.id).await;
        assert_eq!(code(deleted), ErrorCode::Conflict);
    });
    let gateway = Arc::new(SlowGateway::new(0, meanwhile));
    let job = ai_job(env.s(), gateway);
    assert_eq!(run_ai_jobs(env.s(), &job).await, [Finished::Succeeded]);
    assert_eq!(env.view(file.id).await.summary, "A file.");
}

/// A file waiting for a new try has a record and a job: neither is touched.
#[tokio::test]
async fn a_waiting_file_that_is_queued_again_is_not_deleted() {
    let env = env().await;
    let (file, _) = env.waiting_file().await;
    env.tick().await;
    assert_eq!(code(env.delete(file.id).await), ErrorCode::Conflict);
    assert_eq!(env.records().await.len(), 1);
    assert_eq!(env.run_due().await, [Finished::Succeeded]);
    env.view(file.id).await;
}

#[tokio::test]
async fn a_waiting_file_can_be_forgotten_and_is_not_sent_afterwards() {
    let env = env().await;
    let (file, _) = env.waiting_file().await;
    let read = env.read(file.id).await.unwrap();
    assert!(matches!(read, InsightsAnswer::Waiting), "{read:?}");
    let deleted = env.delete(file.id).await.unwrap();
    assert_eq!((deleted.records, deleted.documents), (1, 0));
    env.tick().await;
    assert_eq!(env.run_due().await, []);
    assert_eq!(env.sent().await, 1, "only before the outage was seen");
    assert_eq!(code(env.read(file.id).await), ErrorCode::NoInsights);
}

/// Regression: the sweep listed the waiting files in one transaction and queued them in another
/// without looking again, so a deletion in between was undone and the file sent.
#[tokio::test]
async fn the_sweep_does_not_queue_what_was_deleted_since_it_was_listed() {
    let env = env().await;
    let (file, asked) = env.waiting_file().await;
    env.delete(file.id).await.unwrap();
    let sweep = testing::sweep(env.s());
    assert_eq!(sweep.queue(&asked).await.unwrap(), 0);
    assert_eq!(env.run_due().await, []);
    assert_eq!(env.records().await, []);
}

/// The same gap from the other side: asked for again and made since it was listed, then moved to
/// the trash. The sweep forgets files that may not be sent, but not finished insights.
#[tokio::test]
async fn the_sweep_does_not_drop_what_was_made_since_it_was_listed() {
    let env = env().await;
    let (file, asked) = env.waiting_file().await;
    env.make(file.id).await;
    env.trash(file.id).await;
    let sweep = testing::sweep(env.s());
    assert_eq!(sweep.queue(&asked).await.unwrap(), 0);
    env.document().await;
}
