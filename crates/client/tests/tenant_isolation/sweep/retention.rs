//! Retention policies and legal holds called by the outsiders: lists answer the outsider's own
//! tenant only; A's folder is 404 as a policy's scope and as a hold's target, and A's hold is
//! 404. Nothing is stored in A: the after-sweep snapshot lists its policies and holds.

use rustdrive_client::types::PageQuery;
use rustdrive_client::types::legal_holds::{
    AddHoldTargetsRequest, HoldFilter, HoldOn, ListHoldsQuery, PlaceHoldRequest, ReleaseHoldRequest,
};
use rustdrive_client::types::retention::{
    PreviewRetentionRequest, PutRetentionPolicyRequest, RetentionRules,
};

use super::{Attacker, Case, Expect, admin, case, no_leak, not_found};
use crate::tenant_a::{HOLD, TenantA};

/// One of A's users who is no user of tenant B.
const A_USER: &str = "mallory";

impl Attacker {
    pub(super) async fn retention(&self, a: &TenantA) -> Vec<Case> {
        let mut cases = self.policies(a).await;
        cases.extend(self.holds(a).await);
        cases.into_iter().map(admin).collect()
    }

    async fn policies(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let scope = a.folder.to_string();
        let rules = RetentionRules {
            version_keep_last: Some(1),
            ..RetentionRules::default()
        };
        let preview = PreviewRetentionRequest {
            scope: scope.clone(),
            rules,
        };
        let change = PutRetentionPolicyRequest {
            rules,
            confirmation_token: None,
        };
        vec![
            no_leak("listRetentionPolicies", c.list_retention_policies().await),
            not_found(
                "getRetentionPolicy",
                "A's folder",
                c.get_retention_policy(&scope).await,
            ),
            not_found(
                "previewRetentionPolicy",
                "A's folder",
                c.preview_retention_policy(&preview).await,
            ),
            not_found(
                "putRetentionPolicy",
                "A's folder",
                c.put_retention_policy(&scope, &change).await,
            ),
            not_found(
                "cancelRetentionChange",
                "A's folder",
                c.cancel_retention_change(&scope).await,
            ),
        ]
    }

    async fn holds(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let place = |on| PlaceHoldRequest {
            name: "pwned".into(),
            reason: "pwned".into(),
            targets: vec![on],
        };
        let add = AddHoldTargetsRequest {
            targets: vec![HoldOn::NodeId(self.file)],
        };
        let release = ReleaseHoldRequest {
            reason: "pwned".into(),
            confirm_name: HOLD.into(),
        };
        let all = ListHoldsQuery {
            state: Some(HoldFilter::All),
            ..ListHoldsQuery::default()
        };
        vec![
            no_leak("listLegalHolds", c.list_legal_holds(&all).await),
            not_found(
                "placeLegalHold",
                "A's file",
                c.place_legal_hold(&place(HoldOn::NodeId(a.file))).await,
            ),
            not_found(
                "placeLegalHold",
                "A's drive",
                c.place_legal_hold(&place(HoldOn::DriveId(a.drive))).await,
            ),
            case(
                "placeLegalHold",
                "A's user",
                Expect::UnknownSubject,
                c.place_legal_hold(&place(HoldOn::User(A_USER.into())))
                    .await,
            ),
            not_found("getLegalHold", "A's hold", c.get_legal_hold(a.hold).await),
            not_found(
                "listLegalHoldTargets",
                "A's hold",
                c.list_legal_hold_targets(a.hold, &PageQuery::default())
                    .await,
            ),
            not_found(
                "addLegalHoldTargets",
                "A's hold",
                c.add_legal_hold_targets(a.hold, &add).await,
            ),
            not_found(
                "releaseLegalHold",
                "A's hold",
                c.release_legal_hold(a.hold, &release).await,
            ),
        ]
    }
}
