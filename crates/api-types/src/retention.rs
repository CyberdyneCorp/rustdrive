//! Retention policies (change `retention-legal-hold-worm`, R2 and R3): how long a tenant, a
//! drive or a folder keeps trashed items and old versions. `/v1/admin/retention/policies*`
//! needs the `rustdrive:admin` scope and `drive.admin.retention`; a change also
//! `rustdrive:write`.
//!
//! A scope is `tenant` or a folder's ID; a drive is its root folder.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;

/// The scope of the whole organization, beside folder IDs.
pub const TENANT_SCOPE: &str = "tenant";

/// `forever`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Forever {
    Forever,
}

/// How long an item stays in the trash: a number of days, or `forever`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(untagged)]
pub enum TrashDays {
    Days(u32),
    Forever(Forever),
}

/// A policy's rules. A rule that is absent or `null` is inherited from the next scope up; a
/// policy without any rule is removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RetentionRules {
    /// 1 to 3650, or `forever`.
    #[serde(default)]
    pub trash_days: Option<TrashDays>,
    /// The newest versions kept, the current one included: at least 1.
    #[serde(default)]
    pub version_keep_last: Option<u32>,
    /// Days a version is kept after it stopped being current: 1 to 36500.
    #[serde(default)]
    pub version_keep_days: Option<u32>,
}

/// One stored change of a scope's rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RetentionRevision {
    /// 1, 2, ... per scope.
    pub revision: u32,
    pub rules: RetentionRules,
    #[serde(with = "time::serde::rfc3339")]
    pub effective_at: OffsetDateTime,
    pub created_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// The trash period that applies, and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveTrashDays {
    pub value: TrashDays,
    /// `tenant`, a folder's ID, or `installation` for the configured default.
    pub source: String,
}

/// A version rule that applies, and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveNumber {
    pub value: u32,
    /// `tenant` or a folder's ID.
    pub source: String,
}

/// What applies in a scope now, rule by rule. Without any version rule no version is deleted
/// automatically; with both, a version goes only when both let it go.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveRetention {
    pub trash_days: EffectiveTrashDays,
    pub version_keep_last: Option<EffectiveNumber>,
    pub version_keep_days: Option<EffectiveNumber>,
}

/// A scope's own policy and what applies there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RetentionPolicy {
    /// `tenant`, or the folder's ID.
    pub scope: String,
    /// The revision in force; `null` when the scope never had a policy. Its rules are all `null`
    /// once the policy was removed.
    pub in_force: Option<RetentionRevision>,
    /// The change that waits for its time (`effectiveAt`); it can still be cancelled.
    pub pending: Option<RetentionRevision>,
    pub effective: EffectiveRetention,
}

/// `GET /v1/admin/retention/policies`: the tenant's scope first, always, then every folder with
/// a policy in force or waiting, by ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RetentionPolicyList {
    pub policies: Vec<RetentionPolicy>,
}

/// `POST /v1/admin/retention/policies/preview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreviewRetentionRequest {
    /// `tenant`, or a folder's ID.
    #[schema(example = "tenant")]
    pub scope: String,
    pub rules: RetentionRules,
}

/// What would be due for deletion by the new rules at this moment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DueContent {
    /// Trashed items; a folder trashed as a whole counts once.
    pub trashed_items: u64,
    pub trashed_bytes: u64,
    /// Old versions of files not in the trash.
    pub versions: u64,
    pub version_bytes: u64,
}

/// What a change would do; nothing is changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RetentionPreview {
    /// The scope's policy today.
    pub current: RetentionPolicy,
    /// Something could be deleted sooner: the change needs `confirmationToken` and waits until
    /// `effectiveAt`.
    pub shortens: bool,
    /// When the change would apply if it were confirmed now.
    #[serde(with = "time::serde::rfc3339")]
    pub effective_at: OffsetDateTime,
    /// The change's size. An upper bound: content the organization must keep counts too.
    pub due: DueContent,
    /// Confirms this change, once, by the same person, until any policy changes or `expiresAt`.
    /// Absent when the change needs no confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation_token: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub expires_at: Option<OffsetDateTime>,
}

/// `PUT /v1/admin/retention/policies/{scope}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PutRetentionPolicyRequest {
    /// Replaces all the scope's rules; rules that are all absent remove its policy.
    pub rules: RetentionRules,
    /// The token of a preview of the same change. A shortening without a valid one is 409
    /// `confirmation_invalid`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation_token: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_trash_period_is_a_number_or_forever() {
        let rules = |json| serde_json::from_value::<RetentionRules>(json);
        let days = rules(json!({"trashDays": 30})).unwrap();
        assert_eq!(days.trash_days, Some(TrashDays::Days(30)));
        let forever = rules(json!({"trashDays": "forever", "versionKeepLast": null})).unwrap();
        assert_eq!(
            serde_json::to_value(forever).unwrap(),
            json!({"trashDays": "forever", "versionKeepLast": null, "versionKeepDays": null})
        );
        assert!(rules(json!({"trashDays": "never"})).is_err());
        assert!(rules(json!({"trashDays": -1})).is_err());
    }

    /// The rules replace the scope's, so a misspelled one must not read as "inherit".
    #[test]
    fn an_unknown_rule_is_refused() {
        let body = json!({"rules": {"trashdays": 30}});
        assert!(serde_json::from_value::<PutRetentionPolicyRequest>(body).is_err());
        let body = json!({"trashDays": 30, "rules": {}});
        assert!(serde_json::from_value::<PutRetentionPolicyRequest>(body).is_err());
    }
}
