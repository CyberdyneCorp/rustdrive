//! Legal holds (change `retention-legal-hold-worm`, R6 to R9): content that nobody can delete
//! for good while a hold is on it. `/v1/admin/legal-holds*` needs the `rustdrive:admin` scope and
//! `drive.admin.legal_hold`, which the admin role alone does not imply. Nothing else in the API
//! shows a hold; a refused deletion is 409 `retained`.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

/// What to put a hold on: an object with exactly one of the members.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum HoldOn {
    /// A file with its versions, or a folder with everything below it, live or in the trash. A
    /// drive's root folder stands for the drive.
    NodeId(Uuid),
    /// A drive with everything in it.
    DriveId(Uuid),
    /// A user's subject ID: their personal drive and every version they created anywhere.
    User(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HoldTargetKind {
    File,
    Folder,
    Drive,
    User,
}

/// What a hold is on. IDs only: the permission gives no access to the content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HoldTarget {
    pub kind: HoldTargetKind,
    /// The file or folder; for a drive its root folder. Absent for a user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<Uuid>,
    /// The user's subject ID; absent for the other kinds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

/// A target as the hold has it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HeldTarget {
    pub target: HoldTarget,
    /// Added by a move out of a held folder, not by a person.
    pub derived: bool,
    /// Who added it, or whose move did; `null` for a system action.
    pub added_by: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub added_at: OffsetDateTime,
}

/// `GET /v1/admin/legal-holds/{holdId}/targets`, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HeldTargetList {
    pub targets: Vec<HeldTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// Who lifted a hold, when and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HoldRelease {
    pub by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    pub reason: String,
}

/// A hold. It is never deleted and, once lifted, never active again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LegalHold {
    pub id: Uuid,
    pub name: String,
    pub reason: String,
    pub placed_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub placed_at: OffsetDateTime,
    /// `null` while the hold is active.
    pub release: Option<HoldRelease>,
    /// Targets a person added.
    pub targets: u64,
    /// Targets added by moves out of a held folder.
    pub derived_targets: u64,
}

/// Which holds `GET /v1/admin/legal-holds` lists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HoldFilter {
    /// Only holds that are not lifted (the default).
    #[default]
    Active,
    /// Lifted ones too.
    All,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct ListHoldsQuery {
    /// `active` (default) or `all`.
    #[param(inline)]
    pub state: Option<HoldFilter>,
    /// 1 to 1000, default 100.
    pub page_size: Option<u16>,
    pub page_token: Option<String>,
}

/// `GET /v1/admin/legal-holds`, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LegalHoldList {
    pub holds: Vec<LegalHold>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// `POST /v1/admin/legal-holds`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlaceHoldRequest {
    /// 1 to 200 characters.
    #[schema(example = "Case 2026-114")]
    pub name: String,
    /// 1 to 2000 characters.
    pub reason: String,
    /// 1 to 1000 different targets.
    pub targets: Vec<HoldOn>,
}

/// `POST /v1/admin/legal-holds/{holdId}/targets`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddHoldTargetsRequest {
    /// At least one; with those on the hold already, at most 1000.
    pub targets: Vec<HoldOn>,
}

/// A hold as the request left it; its targets are covered from now on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HoldChange {
    pub hold: LegalHold,
    /// The targets the hold was not on before.
    pub added: Vec<HoldTarget>,
    /// Those of `added` whose permanent deletion had already started: part of their content is
    /// gone and the hold keeps the rest.
    pub partly_deleted: Vec<HoldTarget>,
}

/// `POST /v1/admin/legal-holds/{holdId}/release`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReleaseHoldRequest {
    /// 1 to 2000 characters.
    pub reason: String,
    /// The hold's name, typed by the person who lifts it.
    pub confirm_name: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_target_names_exactly_one_thing() {
        let parse = |json| serde_json::from_value::<HoldOn>(json);
        let id = Uuid::from_u128(7);
        assert_eq!(parse(json!({"nodeId": id})).unwrap(), HoldOn::NodeId(id));
        assert_eq!(parse(json!({"driveId": id})).unwrap(), HoldOn::DriveId(id));
        assert_eq!(
            parse(json!({"user": "alice"})).unwrap(),
            HoldOn::User("alice".into())
        );
        for bad in [
            json!({}),
            json!({"nodeId": id, "driveId": id}),
            json!({"folderId": id}),
        ] {
            assert!(parse(bad.clone()).is_err(), "{bad}");
        }
    }
}
