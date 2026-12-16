//! Retention policies and legal holds (`/v1/admin/retention/policies...`,
//! `/v1/admin/legal-holds...`; retention R20). All need the `rustdrive:admin` scope; policies
//! `drive.admin.retention` (a change also `rustdrive:write`), holds `drive.admin.legal_hold`.

use reqwest::Method;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::legal_holds::{
    AddHoldTargetsRequest, HeldTargetList, HoldChange, LegalHold, LegalHoldList, ListHoldsQuery,
    PlaceHoldRequest, ReleaseHoldRequest,
};
use rustdrive_api_types::retention::{
    PreviewRetentionRequest, PutRetentionPolicyRequest, RetentionPolicy, RetentionPolicyList,
    RetentionPreview, RetentionRevision,
};
use uuid::Uuid;

use crate::client::Client;
use crate::error::Result;

const POLICIES: [&str; 4] = ["v1", "admin", "retention", "policies"];
const HOLDS: [&str; 3] = ["v1", "admin", "legal-holds"];

/// The path of something below `base`.
fn below<'a>(base: &[&'a str], rest: &[&'a str]) -> Vec<&'a str> {
    [base, rest].concat()
}

impl Client {
    /// `GET /v1/admin/retention/policies` (`listRetentionPolicies`): every scope with a policy,
    /// the tenant's first.
    pub async fn list_retention_policies(&self) -> Result<RetentionPolicyList> {
        self.json(self.request(Method::GET, &POLICIES)).await
    }

    /// `GET /v1/admin/retention/policies/{scope}` (`getRetentionPolicy`). `scope` is
    /// [`TENANT_SCOPE`](rustdrive_api_types::retention::TENANT_SCOPE) or a folder's ID.
    pub async fn get_retention_policy(&self, scope: &str) -> Result<RetentionPolicy> {
        let path = below(&POLICIES, &[scope]);
        self.json(self.request(Method::GET, &path)).await
    }

    /// `POST /v1/admin/retention/policies/preview` (`previewRetentionPolicy`): what a change
    /// would make due, and the token that confirms it. Changes nothing.
    pub async fn preview_retention_policy(
        &self,
        request: &PreviewRetentionRequest,
    ) -> Result<RetentionPreview> {
        let path = below(&POLICIES, &["preview"]);
        self.json(self.request(Method::POST, &path).json(request))
            .await
    }

    /// `PUT /v1/admin/retention/policies/{scope}` (`putRetentionPolicy`): replace a scope's
    /// rules. A shortening needs the preview's token and is `pending` in the answer.
    pub async fn put_retention_policy(
        &self,
        scope: &str,
        request: &PutRetentionPolicyRequest,
    ) -> Result<RetentionPolicy> {
        let path = below(&POLICIES, &[scope]);
        self.json(self.request(Method::PUT, &path).json(request))
            .await
    }

    /// `DELETE /v1/admin/retention/policies/{scope}/pending` (`cancelRetentionChange`): cancel
    /// the change that waits for its time and return it.
    pub async fn cancel_retention_change(&self, scope: &str) -> Result<RetentionRevision> {
        let path = below(&POLICIES, &[scope, "pending"]);
        self.json(self.request(Method::DELETE, &path)).await
    }

    /// `GET /v1/admin/legal-holds` (`listLegalHolds`): one page of holds, newest first.
    pub async fn list_legal_holds(&self, query: &ListHoldsQuery) -> Result<LegalHoldList> {
        self.json(self.request(Method::GET, &HOLDS).query(query))
            .await
    }

    /// `POST /v1/admin/legal-holds` (`placeLegalHold`).
    pub async fn place_legal_hold(&self, request: &PlaceHoldRequest) -> Result<HoldChange> {
        self.json(self.request(Method::POST, &HOLDS).json(request))
            .await
    }

    /// `GET /v1/admin/legal-holds/{holdId}` (`getLegalHold`).
    pub async fn get_legal_hold(&self, hold_id: Uuid) -> Result<LegalHold> {
        let id = hold_id.to_string();
        self.json(self.request(Method::GET, &below(&HOLDS, &[&id])))
            .await
    }

    /// `GET /v1/admin/legal-holds/{holdId}/targets` (`listLegalHoldTargets`), oldest first.
    pub async fn list_legal_hold_targets(
        &self,
        hold_id: Uuid,
        query: &PageQuery,
    ) -> Result<HeldTargetList> {
        let id = hold_id.to_string();
        let builder = self.request(Method::GET, &below(&HOLDS, &[&id, "targets"]));
        self.json(builder.query(query)).await
    }

    /// `POST /v1/admin/legal-holds/{holdId}/targets` (`addLegalHoldTargets`).
    pub async fn add_legal_hold_targets(
        &self,
        hold_id: Uuid,
        request: &AddHoldTargetsRequest,
    ) -> Result<HoldChange> {
        let id = hold_id.to_string();
        let builder = self.request(Method::POST, &below(&HOLDS, &[&id, "targets"]));
        self.json(builder.json(request)).await
    }

    /// `POST /v1/admin/legal-holds/{holdId}/release` (`releaseLegalHold`): lift a hold for
    /// good.
    pub async fn release_legal_hold(
        &self,
        hold_id: Uuid,
        request: &ReleaseHoldRequest,
    ) -> Result<LegalHold> {
        let id = hold_id.to_string();
        let builder = self.request(Method::POST, &below(&HOLDS, &[&id, "release"]));
        self.json(builder.json(request)).await
    }
}
