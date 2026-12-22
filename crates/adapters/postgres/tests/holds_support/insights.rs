//! AI insights over a [`Stack`]: a consent, the `ai.process` job with a fake gateway, and
//! `ai.sweep`.

use std::sync::Arc;

use rustdrive_application::RequestContext;
use rustdrive_application::fakes::FakeModelGateway;
use rustdrive_application::jobs::Finished;
use rustdrive_application::ports::model_gateway::ModelGateway;
use rustdrive_application::usecases::ai::testing;
use rustdrive_application::usecases::ai::{InsightsAnswer, request_insights};
use rustdrive_domain::{BlobId, NodeId, Permission, Scope};
use uuid::Uuid;

use super::Stack;

impl Stack {
    /// An administrator who may consent for the organization.
    pub fn ai_admin(&self) -> RequestContext {
        let mut admin = self.alice.clone();
        admin.scopes.insert(Scope::Admin);
        admin.permissions.insert(Permission::AdminAi);
        admin
    }

    pub async fn consent(&self) {
        testing::consent(&self.services, &self.ai_admin()).await;
    }

    /// Alice asks for the insights of `file`; the organization consented.
    pub async fn ask_insights(&self, file: NodeId) {
        self.consent().await;
        let answer = request_insights(&self.services, &self.alice, file).await;
        assert!(matches!(answer, Ok(InsightsAnswer::Pending)), "{answer:?}");
    }

    /// Runs the queued `ai.process` jobs with `gateway`; how each ended.
    pub async fn run_ai(&self, gateway: Arc<dyn ModelGateway>) -> Vec<Finished> {
        let job = testing::ai_job(&self.services, gateway);
        testing::run_ai_jobs(&self.services, &job).await
    }

    /// Makes the insights of `file`'s current version and returns their document.
    pub async fn make_insights(&self, file: NodeId) -> BlobId {
        self.ask_insights(file).await;
        let finished = self.run_ai(Arc::new(FakeModelGateway::default())).await;
        assert_eq!(finished, [Finished::Succeeded]);
        let sql = "SELECT i.blob_id FROM ai_insights i
                   JOIN versions v ON v.tenant_id = i.tenant_id AND v.blob_id = i.source_blob_id
                   JOIN nodes n ON n.tenant_id = v.tenant_id AND n.current_version_id = v.id
                   WHERE n.id = $1";
        let document: Uuid = sqlx::query_scalar(sql)
            .bind(file.as_uuid())
            .fetch_one(self.db.pool())
            .await
            .unwrap();
        BlobId::from_uuid(document)
    }

    /// One pass of a new `ai.sweep`, which looks for contents without an eligible file too.
    pub async fn sweep_insights(&self) {
        testing::tick(&testing::sweep(&self.services))
            .await
            .unwrap();
    }

    /// How many insight records the shard holds.
    pub async fn insights(&self) -> i64 {
        self.number("SELECT count(*) FROM ai_insights").await
    }

    /// Audited purges of insights for `cause`.
    pub async fn insights_purged(&self, cause: &str) -> i64 {
        self.number(&format!(
            "SELECT count(*) FROM events WHERE kind = 'ai.purged' AND audited
             AND payload->>'cause' = '{cause}'"
        ))
        .await
    }
}
