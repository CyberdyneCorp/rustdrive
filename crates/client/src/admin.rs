//! Tenant administration (`/v1/admin/...`): audit log, keys and jobs. Each needs the
//! `rustdrive:admin` scope and the matching `drive.admin.*` permission.

use reqwest::Method;
use rustdrive_api_types::admin::{
    AuditPage, AuditQuery, Job, JobList, KeyRotation, KeyStatus, ListJobsQuery, ShredRequest,
    VerifyAuditReport, VerifyAuditRequest,
};
use uuid::Uuid;

use crate::client::Client;
use crate::content::ByteStream;
use crate::error::Result;

const V1: &str = "v1";
const ADMIN: &str = "admin";

impl Client {
    /// `GET /v1/admin/audit` (`listAudit`): one page of the audit log.
    pub async fn list_audit(&self, query: &AuditQuery) -> Result<AuditPage> {
        let builder = self
            .request(Method::GET, &[V1, ADMIN, "audit"])
            .query(query);
        self.json(builder).await
    }

    /// `GET /v1/admin/audit/export` (`exportAudit`): the log as JSON lines, streamed.
    pub async fn export_audit(&self, query: &AuditQuery) -> Result<ByteStream> {
        let builder = self
            .request(Method::GET, &[V1, ADMIN, "audit", "export"])
            .query(query);
        Ok(ByteStream::new(self.send(builder).await?))
    }

    /// `POST /v1/admin/audit/verify` (`verifyAudit`): check the hash chain and checkpoints.
    pub async fn verify_audit(&self, request: &VerifyAuditRequest) -> Result<VerifyAuditReport> {
        let builder = self
            .request(Method::POST, &[V1, ADMIN, "audit", "verify"])
            .json(request);
        self.json(builder).await
    }

    /// `GET /v1/admin/jobs` (`listJobs`).
    pub async fn list_jobs(&self, query: &ListJobsQuery) -> Result<JobList> {
        let builder = self.request(Method::GET, &[V1, ADMIN, "jobs"]).query(query);
        self.json(builder).await
    }

    /// `POST /v1/admin/jobs/{jobId}/requeue` (`requeueJob`): run a dead job again.
    pub async fn requeue_job(&self, job_id: Uuid) -> Result<Job> {
        let id = job_id.to_string();
        let builder = self.request(Method::POST, &[V1, ADMIN, "jobs", id.as_str(), "requeue"]);
        self.json(builder).await
    }

    /// `GET /v1/admin/keys` (`keyStatus`).
    pub async fn key_status(&self) -> Result<KeyStatus> {
        self.json(self.request(Method::GET, &[V1, ADMIN, "keys"]))
            .await
    }

    /// `POST /v1/admin/keys/rotate` (`rotateKeys`): start rotating the tenant KEK.
    pub async fn rotate_keys(&self) -> Result<KeyRotation> {
        self.json(self.request(Method::POST, &[V1, ADMIN, "keys", "rotate"]))
            .await
    }

    /// `POST /v1/admin/keys/shred` (`shredKeys`): destroy a blob's or the tenant's key.
    /// Irreversible.
    pub async fn shred_keys(&self, request: &ShredRequest) -> Result<()> {
        let builder = self
            .request(Method::POST, &[V1, ADMIN, "keys", "shred"])
            .json(request);
        self.empty(builder).await.map(drop)
    }
}
