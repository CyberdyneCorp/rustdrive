//! S3 bucket aliases (`/v1/admin/bucket-aliases`, phase 4a, decisions C6 and C16 of D-4a.6):
//! admin-defined bucket names for folders. Aliases share the bucket namespace with drive slugs
//! and are S3 only.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

/// `POST /v1/admin/bucket-aliases` (`rustdrive:admin` and the admin role).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateBucketAliasRequest {
    /// A bucket name: 3 to 63 characters of `a-z`, `0-9` and `-`, starting and ending with a
    /// letter or digit, not `personal`. A drive slug or another alias with the same name is
    /// 409 `name_conflict`.
    #[schema(example = "invoices")]
    pub name: String,
    /// The folder the bucket maps to; the caller must be able to read it.
    pub folder_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BucketAlias {
    pub name: String,
    pub folder_id: Uuid,
    pub created_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// `GET /v1/admin/bucket-aliases`, by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BucketAliasList {
    pub aliases: Vec<BucketAlias>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}
