//! The plan table and level policy from the configuration (`quotas.*`, Q1, Q13, Q20).

use std::collections::BTreeMap;

use rustdrive_domain::{LevelPolicy, PlanName};

use crate::ports::InitialPlan;

/// One plan's limits (`quotas.plans.<plan>`). Later limits become sibling fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanLimits {
    pub storage_bytes: u64,
}

/// What the use cases read of `quotas.*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaSettings {
    /// The plan table; empty: no limit anywhere (usage is still metered).
    pub plans: BTreeMap<PlanName, PlanLimits>,
    /// The plan of a tenant without a current entitlement; one of `plans` when any is
    /// configured (checked at startup).
    pub fallback_plan: PlanName,
    pub levels: LevelPolicy,
}

impl Default for QuotaSettings {
    fn default() -> Self {
        Self {
            plans: BTreeMap::new(),
            fallback_plan: PlanName::parse("free").unwrap_or_else(|_| unreachable!()),
            levels: LevelPolicy::default(),
        }
    }
}

impl QuotaSettings {
    /// Whether any limit applies in this installation.
    pub fn enforced(&self) -> bool {
        !self.plans.is_empty()
    }

    /// The storage limit of `plan`; `None` when it is not configured.
    pub fn limit_of(&self, plan: &PlanName) -> Option<u64> {
        self.plans.get(plan).map(|p| p.storage_bytes)
    }

    /// What a new tenant starts on: the fallback plan and its limit, or nothing without plans.
    pub fn initial_plan(&self) -> InitialPlan {
        if !self.enforced() {
            return InitialPlan {
                plan: None,
                limit_bytes: None,
            };
        }
        InitialPlan {
            plan: Some(self.fallback_plan.clone()),
            limit_bytes: self.limit_of(&self.fallback_plan),
        }
    }
}
