//! AI insights of a file (`/v1/files/{fileId}/insights`) and the organization's consent to them
//! (`/v1/admin/ai`; change `ai-metadata-pipeline`, AI2 and AI18).

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::labels::Label;

/// What a model wrote about a file. **Untrusted text**: a file can make the model write anything.
/// Show it as plain text, never as markup, and say that an AI wrote it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Insights {
    pub file_id: Uuid,
    /// The version they are about: the file's current one.
    pub version_id: Uuid,
    pub summary: String,
    /// The language of the content, as the model named it.
    #[schema(example = "en")]
    pub language: String,
    /// The text found in a picture; absent for other files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Labels of the organization's catalog that may fit. None is on the file until somebody
    /// attaches it.
    pub suggested_labels: Vec<Label>,
    /// Only the beginning of the file was read.
    pub truncated: bool,
    /// Made by an earlier version of the pipeline.
    pub outdated: bool,
    /// The models that answered.
    pub models: Vec<String>,
    /// Who ran them, as the operator names them.
    pub provider: String,
    #[serde(with = "time::serde::rfc3339")]
    pub made_at: OffsetDateTime,
}

/// Why there are no insights yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum InsightsProgress {
    /// They are queued or being made.
    Making,
    /// The model service cannot take the file now. It is tried again without asking anew, which
    /// may take hours.
    Waiting,
}

/// The 202 answer: ask again after `Retry-After` seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct InsightsPending {
    pub state: InsightsProgress,
}

/// Where an organization's consent stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AiConsentState {
    /// Nobody consented yet.
    None,
    /// Files may be sent when somebody asks.
    InForce,
    /// The provider or its notice changed since: nothing is sent or shown until an administrator
    /// consents again.
    Lapsed,
    Withdrawn,
}

/// Who receives the files, as the operator describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AiProviderNotice {
    #[schema(example = "example-gateway")]
    pub id: String,
    /// The operator's notice, in full: who runs the service, where, and what it keeps. Plain
    /// text.
    pub notice: String,
    /// SHA-256 of `notice`, lowercase hex: a consent sends it back.
    pub notice_sha256: String,
    /// `false`: files travel to the service unencrypted, which the administrator must be told.
    pub encrypted_transport: bool,
}

/// The last consent given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AiConsent {
    /// The provider consented to.
    pub provider_id: String,
    /// The notice consented to.
    pub notice_sha256: String,
    pub given_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub given_at: OffsetDateTime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawn_by: Option<String>,
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub withdrawn_at: Option<OffsetDateTime>,
}

/// One UTC day of use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AiUsageDay {
    /// `YYYY-MM-DD`.
    #[schema(example = "2026-12-22")]
    pub day: String,
    /// Files asked for.
    pub files: u64,
    /// Tokens the model service counted, sent and received.
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// `GET /v1/admin/ai`: the organization's side of AI processing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AdminAi {
    pub state: AiConsentState,
    /// Who would receive the files. Absent only in the answer to a withdrawal while the operator
    /// has the feature off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<AiProviderNotice>,
    /// Absent when nobody consented yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consent: Option<AiConsent>,
    /// Files the organization may have described per UTC day.
    pub daily_files: u32,
    /// The days of the last 30 on which something was used, oldest first.
    pub usage: Vec<AiUsageDay>,
}

/// `PUT /v1/admin/ai`: consent, or withdraw the consent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PutAdminAi {
    /// `true` consents, `false` withdraws.
    pub enabled: bool,
    /// Required to consent: `provider.id` as the administrator was shown it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    /// Required to consent: `provider.noticeSha256` as the administrator was shown it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice_sha256: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_consent_with_an_unknown_field_is_refused() {
        let body = r#"{"enabled":true,"providerId":"x","noticeSHA256":"y"}"#;
        assert!(serde_json::from_str::<PutAdminAi>(body).is_err());
    }
}
