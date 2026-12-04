//! The JSON of Pyloros' `openapi/rebac.yaml` (v0.1.0) and how its answers map to the port.

use reqwest::StatusCode;
use rustdrive_application::ports::{Decision, RebacError};
use rustdrive_domain::{ObjectRef, RelSubject, Relationship, RelationshipBatch, RelationshipOp};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// `ObjectRef` of the API: a type name and an id. Users and organizations are built-in types.
#[derive(Debug, Serialize)]
pub struct WireRef {
    #[serde(rename = "type")]
    pub ty: &'static str,
    pub id: String,
}

impl WireRef {
    pub fn object(object: ObjectRef) -> Self {
        Self {
            ty: object.ty().as_str(),
            id: object.id().to_string(),
        }
    }

    fn subject(subject: &RelSubject) -> Self {
        match subject {
            RelSubject::User(id) => Self {
                ty: "user",
                id: id.as_str().to_owned(),
            },
            RelSubject::Org(id) => Self {
                ty: "organization",
                id: id.as_str().to_owned(),
            },
            RelSubject::Object(object) => Self::object(*object),
        }
    }
}

/// `Assignment`: one relationship.
#[derive(Debug, Serialize)]
pub struct Assignment {
    object: WireRef,
    relation: &'static str,
    subject: WireRef,
}

impl From<&Relationship> for Assignment {
    fn from(r: &Relationship) -> Self {
        Self {
            object: WireRef::object(r.object()),
            relation: r.relation().as_str(),
            subject: WireRef::subject(r.subject()),
        }
    }
}

/// `Batch`: the writes and deletes of one atomic relationship change.
#[derive(Debug, Default, Serialize)]
pub struct Batch {
    writes: Vec<Assignment>,
    deletes: Vec<Assignment>,
}

impl From<&RelationshipBatch> for Batch {
    fn from(batch: &RelationshipBatch) -> Self {
        let mut wire = Batch::default();
        for op in batch.ops() {
            match op {
                RelationshipOp::Write(r) => wire.writes.push(r.into()),
                RelationshipOp::Delete(r) => wire.deletes.push(r.into()),
            }
        }
        wire
    }
}

#[derive(Debug, Serialize)]
pub struct CheckRequest {
    pub user_id: Uuid,
    pub object: WireRef,
    pub permission: &'static str,
}

#[derive(Debug, Serialize)]
pub struct BulkItem {
    pub object: WireRef,
    pub permission: &'static str,
}

#[derive(Debug, Serialize)]
pub struct BulkRequest {
    pub user_id: Uuid,
    pub checks: Vec<BulkItem>,
}

#[derive(Debug, Serialize)]
pub struct LookupRequest<'a> {
    pub user_id: Uuid,
    #[serde(rename = "type")]
    pub ty: &'static str,
    pub permission: &'static str,
    pub limit: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<&'a str>,
}

#[derive(Debug, Deserialize)]
pub struct DecisionResponse {
    pub allowed: bool,
}

/// One result of a bulk check: a decision, or `{"error": "unavailable"}`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum BulkResult {
    Decided { allowed: bool },
    Failed { error: String },
}

impl From<BulkResult> for Decision {
    fn from(result: BulkResult) -> Self {
        match result {
            BulkResult::Decided { allowed: true } => Decision::Allowed,
            BulkResult::Decided { allowed: false } => Decision::Denied,
            BulkResult::Failed { .. } => Decision::Undetermined,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct BulkResponse {
    pub results: Vec<BulkResult>,
}

#[derive(Debug, Deserialize)]
pub struct ResourcesResponse {
    pub objects: Vec<String>,
    pub next_cursor: Option<String>,
}

/// Pyloros' problem document; batch and bulk refusals name the offending operation.
#[derive(Debug, Default, Deserialize)]
struct Problem {
    #[serde(default)]
    detail: String,
    operation: Option<String>,
    index: Option<u64>,
}

/// Maps a non-success status to the port's error. Overload, timeouts and server errors
/// (including the 503 of an undecidable check) are `Unavailable`; every other refusal means
/// the request or the configuration is wrong and is `Rejected`, with Pyloros' reason.
pub fn status_error(call: &str, status: StatusCode, body: &str) -> RebacError {
    if status.is_server_error()
        || status == StatusCode::TOO_MANY_REQUESTS
        || status == StatusCode::REQUEST_TIMEOUT
    {
        return RebacError::Unavailable(format!("{call}: Pyloros answered {status}"));
    }
    RebacError::Rejected(format!(
        "{call}: Pyloros answered {status}: {}",
        reason(body)
    ))
}

fn reason(body: &str) -> String {
    let Ok(problem) = serde_json::from_str::<Problem>(body) else {
        return body.chars().take(200).collect();
    };
    match (problem.operation, problem.index) {
        (Some(op), Some(i)) => format!("{} ({op}[{i}])", problem.detail),
        (None, Some(i)) => format!("{} (item {i})", problem.detail),
        _ => problem.detail,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_domain::{NodeId, ScopedSubject, ShareRole, SubjectId, TenantId};
    use serde_json::json;

    #[test]
    fn a_relationship_batch_serializes_as_writes_and_deletes() {
        let t = TenantId::from_uuid(Uuid::from_u128(1));
        let folder = ObjectRef::folder(t, NodeId::from_uuid(Uuid::from_u128(2)));
        let file = ObjectRef::file(t, NodeId::from_uuid(Uuid::from_u128(3)));
        let user = ScopedSubject::caller(t, SubjectId::new("u-1"));
        let batch = RelationshipBatch::new(vec![
            RelationshipOp::Write(Relationship::parent(file, folder).unwrap()),
            RelationshipOp::Delete(Relationship::grant(file, ShareRole::Editor, &user).unwrap()),
        ])
        .unwrap();
        let file_ref = json!({"type": "file", "id": Uuid::from_u128(3).to_string()});
        assert_eq!(
            serde_json::to_value(Batch::from(&batch)).unwrap(),
            json!({
                "writes": [{
                    "object": file_ref,
                    "relation": "parent",
                    "subject": {"type": "folder", "id": Uuid::from_u128(2).to_string()},
                }],
                "deletes": [{
                    "object": file_ref,
                    "relation": "editor",
                    "subject": {"type": "user", "id": "u-1"},
                }],
            })
        );
    }

    #[test]
    fn bulk_results_map_to_decisions() {
        let body = r#"{"results":[{"allowed":true},{"allowed":false},{"error":"unavailable"}]}"#;
        let parsed: BulkResponse = serde_json::from_str(body).unwrap();
        let decisions: Vec<Decision> = parsed.results.into_iter().map(Into::into).collect();
        assert_eq!(
            decisions,
            [Decision::Allowed, Decision::Denied, Decision::Undetermined]
        );
    }

    #[test]
    fn server_errors_are_unavailable_and_refusals_are_rejected() {
        for status in [500, 502, 503, 504, 429, 408] {
            let status = StatusCode::from_u16(status).unwrap();
            assert!(matches!(
                status_error("check", status, ""),
                RebacError::Unavailable(_)
            ));
        }
        let body = r#"{"type":"about:blank","title":"Invalid assignment","detail":"Invalid assignment","status":422,"operation":"writes","index":1}"#;
        let err = status_error("write", StatusCode::UNPROCESSABLE_ENTITY, body);
        assert_eq!(
            err,
            RebacError::Rejected(
                "write: Pyloros answered 422 Unprocessable Entity: Invalid assignment (writes[1])"
                    .into()
            )
        );
        for status in [400, 401, 403, 409, 413, 415] {
            let status = StatusCode::from_u16(status).unwrap();
            assert!(matches!(
                status_error("check", status, "nope"),
                RebacError::Rejected(_)
            ));
        }
    }
}
