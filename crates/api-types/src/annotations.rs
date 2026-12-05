//! Anchored annotations on files (`/v1/files/{fileId}/annotations`).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

/// Where an annotation or comment points. Requests send it as JSON and the server validates
/// it, so an unknown type, a missing field, an end before its start or a box outside the unit
/// square is 422 `invalid_anchor`, not a 400.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Anchor {
    /// Characters `start..end` of the text, counted in Unicode code points (an emoji is one),
    /// `start <= end`.
    TextRange { start: u64, end: u64 },
    /// A box on a page (from 1), in coordinates normalized to the page: `x`, `y`, `w`, `h`
    /// within 0 and 1, `w` and `h` positive, the box inside the page.
    Bbox {
        page: u32,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    },
    /// Milliseconds `start_ms..end_ms` of audio or video, `start_ms <= end_ms`.
    TimeRange { start_ms: u64, end_ms: u64 },
}

/// Who resolved an annotation or a comment thread, and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Resolution {
    pub resolved_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub resolved_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Annotation {
    pub id: Uuid,
    pub file_id: Uuid,
    /// The version annotated: the current one when it was created.
    pub version_id: Uuid,
    /// Whether `versionId` is still the file's current version.
    pub on_current_version: bool,
    pub anchor: Anchor,
    /// The client's JSON object (text, color, shape...), as given.
    #[schema(value_type = Object)]
    pub body: Value,
    pub author: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub edited_at: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<Resolution>,
}

/// Oldest first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AnnotationList {
    pub annotations: Vec<Annotation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// `POST /v1/files/{fileId}/annotations` (needs `comment`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateAnnotationRequest {
    #[schema(value_type = Anchor)]
    pub anchor: Value,
    /// A JSON object of at most 32 KiB serialized (400 otherwise, 413 when larger).
    #[schema(value_type = Object)]
    pub body: Value,
}

/// `PATCH /v1/files/{fileId}/annotations/{annotationId}`. Only the author edits `body`; any
/// commenter resolves (`resolved: true`) or reopens (`false`). Absent properties stay unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAnnotationRequest {
    /// The new body: a JSON object of at most 32 KiB serialized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<Object>)]
    pub body: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct ListAnnotationsQuery {
    /// Only annotations of this version.
    pub version_id: Option<Uuid>,
    /// Only resolved (`true`) or open (`false`) annotations.
    pub resolved: Option<bool>,
    pub page_size: Option<u16>,
    pub page_token: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn anchors_use_the_architecture_docs_json() {
        let cases = [
            (
                Anchor::TextRange { start: 1, end: 4 },
                json!({"type": "text_range", "start": 1, "end": 4}),
            ),
            (
                Anchor::Bbox {
                    page: 3,
                    x: 0.12,
                    y: 0.4,
                    w: 0.2,
                    h: 0.05,
                },
                json!({"type": "bbox", "page": 3, "x": 0.12, "y": 0.4, "w": 0.2, "h": 0.05}),
            ),
            (
                Anchor::TimeRange {
                    start_ms: 5000,
                    end_ms: 9000,
                },
                json!({"type": "time_range", "start_ms": 5000, "end_ms": 9000}),
            ),
        ];
        for (anchor, wire) in cases {
            assert_eq!(serde_json::to_value(&anchor).unwrap(), wire);
            assert_eq!(serde_json::from_value::<Anchor>(wire).unwrap(), anchor);
        }
    }
}
