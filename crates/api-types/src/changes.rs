//! The change feed (`/v1/changes`).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

/// `GET /v1/changes/start-cursor`: a cursor at the current end of the feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct StartCursor {
    pub cursor: String,
}

/// One state change. Carries IDs and changed fields, never file content.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    /// Event kind, e.g. `file.renamed` or `version.created`.
    pub kind: String,
    pub file_id: Option<Uuid>,
    pub drive_id: Option<Uuid>,
    /// Subject of the user who made the change; absent for system changes.
    pub actor: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// Changed fields, e.g. `{"name": {"old": "a", "new": "b"}}`.
    #[schema(value_type = Object)]
    pub fields: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ChangeList {
    /// In commit order.
    pub changes: Vec<Change>,
    /// Resume from here; always present.
    pub next_cursor: String,
    /// `true`: the feed has nothing more for now; poll again later. `false`: more changes,
    /// visible to you or not, are waiting after `nextCursor`, even when this page is short or
    /// empty; call again at once.
    pub up_to_date: bool,
}

/// `GET /v1/changes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct ListChangesQuery {
    pub cursor: String,
    /// Only changes in this drive.
    pub drive_id: Option<Uuid>,
    pub page_size: Option<u16>,
}

/// `GET /v1/changes/watch` (Server-Sent Events). The cursor comes from `Last-Event-ID`
/// (which wins) or `cursor`; with neither the stream starts at the end of the feed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct WatchChangesQuery {
    /// A change-feed cursor; every message's `id` is one too.
    pub cursor: Option<String>,
    /// Only changes in this drive.
    pub drive_id: Option<Uuid>,
    /// Comma-separated event kinds of the feed, e.g. `file.created,version.created`; another
    /// kind is 400.
    pub kinds: Option<String>,
}
