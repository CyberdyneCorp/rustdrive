//! The `operator` plan source (quotas Q4, the default while Pyloros cannot be read by a
//! service): a tenant's one "entitlement" is the plan an operator recorded with
//! `rustdrive admin quota plan`, read from `tenant_quotas`. It resolves, expires and falls back
//! exactly like a Pyloros grant, so switching to `pyloros` later is a configuration change.

use std::sync::Arc;

use async_trait::async_trait;
use rustdrive_domain::{OrgId, PlanName, PlanStatus, Timestamp};

use crate::ports::{DirectoryError, Entitlement, EntitlementDirectory};
use crate::uow::UnitOfWork;

/// The entitlement ID of an operator-recorded plan.
pub const OPERATOR_ENTITLEMENT: &str = "operator";

/// Reads the plans operators recorded, through the shard's database.
#[derive(Debug, Clone)]
pub struct OperatorPlans {
    uow: Arc<dyn UnitOfWork>,
}

impl OperatorPlans {
    pub fn new(uow: Arc<dyn UnitOfWork>) -> Self {
        Self { uow }
    }

    async fn recorded(&self, org: &OrgId) -> Result<Option<Entitlement>, crate::AppError> {
        let mut tx = self.uow.begin().await?;
        let Some(tenant) = tx.tenants().find_by_org(org).await? else {
            return Ok(None);
        };
        let quota = tx.quotas().get(tenant.id).await?;
        tx.rollback().await?;
        let Some(quota) = quota else {
            return Ok(None);
        };
        let expires = quota.operator_plan_expires_at;
        Ok(quota
            .operator_plan
            .map(|plan| recorded_grant(org, &plan, expires)))
    }
}

/// The grant an operator-recorded `plan` stands for.
pub(crate) fn recorded_grant(
    org: &OrgId,
    plan: &PlanName,
    expires_at: Option<Timestamp>,
) -> Entitlement {
    Entitlement {
        id: OPERATOR_ENTITLEMENT.to_owned(),
        product_key: String::new(),
        plan: plan.as_str().to_owned(),
        status: "active".to_owned(),
        organization_id: Some(org.as_str().to_owned()),
        user_id: None,
        expires_at,
        revoked_at: None,
    }
}

#[async_trait]
impl EntitlementDirectory for OperatorPlans {
    fn source(&self) -> PlanStatus {
        PlanStatus::Operator
    }

    async fn organization_entitlements(
        &self,
        org: &OrgId,
        _product_key: &str,
    ) -> Result<Vec<Entitlement>, DirectoryError> {
        let recorded = self
            .recorded(org)
            .await
            .map_err(|e| DirectoryError::Unavailable(e.detail().to_owned()))?;
        Ok(recorded.into_iter().collect())
    }
}
