//! AI insights of a file (`/v1/files/{fileId}/insights`) and the organization's consent
//! (`/v1/admin/ai`). Ask only for files whose `canDescribe` is true.
//!
//! **What a model wrote is untrusted**: print it as text only, through
//! [`plain_text`](crate::plain_text).
//! While the feature is off every call answers 404 `ai_off`
//! ([`ErrorCode::AiOff`](crate::types::ErrorCode::AiOff)).

use std::time::Duration;

use reqwest::header::RETRY_AFTER;
use reqwest::{Method, Response, StatusCode};
use rustdrive_api_types::insights::{
    AdminAi, Insights, InsightsPending, InsightsProgress, PutAdminAi,
};
use uuid::Uuid;

use crate::client::{Client, decode, header_str};
use crate::error::Result;
use crate::files::file_path;

/// How long to wait before asking again when the server does not say.
const DEFAULT_RETRY: Duration = Duration::from_secs(2);

/// What a request about a file's insights answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InsightsAnswer {
    /// 200.
    Ready(Box<Insights>),
    /// 202: being made, or waiting for the model service; read again after this long.
    Pending {
        progress: InsightsProgress,
        retry_after: Duration,
    },
}

impl InsightsAnswer {
    async fn from_response(response: Response) -> Result<Self> {
        if response.status() != StatusCode::ACCEPTED {
            return decode(response).await.map(Self::Ready);
        }
        let retry_after = header_str(response.headers(), RETRY_AFTER.as_str())
            .and_then(|v| v.trim().parse().ok())
            .map_or(DEFAULT_RETRY, Duration::from_secs);
        let pending: InsightsPending = decode(response).await?;
        Ok(Self::Pending {
            progress: pending.state,
            retry_after,
        })
    }
}

impl Client {
    /// `GET /v1/files/{fileId}/insights` (`getFileInsights`): reads them and asks for nothing.
    /// 404 `no_insights` when there are none.
    pub async fn file_insights(&self, file_id: Uuid) -> Result<InsightsAnswer> {
        self.insights(Method::GET, file_id).await
    }

    /// `POST /v1/files/{fileId}/insights` (`requestFileInsights`): asks for them, which sends
    /// the file to the organization's provider unless they exist.
    pub async fn request_file_insights(&self, file_id: Uuid) -> Result<InsightsAnswer> {
        self.insights(Method::POST, file_id).await
    }

    /// `DELETE /v1/files/{fileId}/insights` (`deleteFileInsights`). 409 `conflict` while they
    /// are being made.
    pub async fn delete_file_insights(&self, file_id: Uuid) -> Result<()> {
        let path = file_path(file_id, &["insights"]);
        self.empty(self.request(Method::DELETE, &path))
            .await
            .map(drop)
    }

    async fn insights(&self, method: Method, file_id: Uuid) -> Result<InsightsAnswer> {
        let request = self.request(method, &file_path(file_id, &["insights"]));
        InsightsAnswer::from_response(self.send(request).await?).await
    }

    /// `GET /v1/admin/ai` (`getAdminAi`): the provider's notice, the consent and its use. Needs
    /// `rustdrive:admin` and `drive.admin.ai`.
    pub async fn get_admin_ai(&self) -> Result<AdminAi> {
        self.json(self.request(Method::GET, &["v1", "admin", "ai"]))
            .await
    }

    /// `PUT /v1/admin/ai` (`putAdminAi`): consents to the provider and notice that
    /// [`Client::get_admin_ai`] showed, or withdraws the consent.
    pub async fn put_admin_ai(&self, request: &PutAdminAi) -> Result<AdminAi> {
        let builder = self
            .request(Method::PUT, &["v1", "admin", "ai"])
            .json(request);
        self.json(builder).await
    }
}
