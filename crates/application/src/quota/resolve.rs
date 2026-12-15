//! Which entitlement names a tenant's plan (quotas Q2).
//!
//! Only the organization's grants count, and only current ones (active, not revoked, not
//! expired at the sync time). Among them the configured plan with the largest storage limit
//! wins (ties by plan name), so a tenant briefly holding an old and a new plan gets the better
//! one. Grants whose plan is empty or missing from the plan table are ignored while another
//! resolves; when none does the tenant gets the fallback plan with status `unknown_plan`. No
//! current grant: the fallback plan, status `fallback`. Without any configured plan nothing is
//! limited: the plan is recorded, the limit is `None`.

use rustdrive_domain::{OrgId, PlanName, PlanStatus, Timestamp};

use super::QuotaSettings;
use crate::ports::{Entitlement, SyncedPlan};

/// What the grants resolve to, and the plan names that could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub plan: SyncedPlan,
    /// The current grants' plans missing from the plan table (or empty), when none resolved.
    pub unknown: Vec<String>,
}

/// A current grant and its configured plan.
struct Candidate<'a> {
    grant: &'a Entitlement,
    plan: PlanName,
    limit: Option<u64>,
}

/// Resolves `org`'s plan from `grants` at `at`; `source` is the status of a resolved plan
/// ([`PlanStatus::Entitled`] or [`PlanStatus::Operator`]).
pub fn resolve(
    grants: &[Entitlement],
    org: &OrgId,
    settings: &QuotaSettings,
    source: PlanStatus,
    at: Timestamp,
) -> Resolved {
    let current: Vec<&Entitlement> = grants
        .iter()
        .filter(|g| g.is_current_for(org, at))
        .collect();
    let best = current
        .iter()
        .filter_map(|grant| candidate(grant, settings))
        .max_by(|a, b| a.limit.cmp(&b.limit).then_with(|| b.plan.cmp(&a.plan)));
    if let Some(best) = best {
        return Resolved {
            plan: SyncedPlan {
                status: source,
                entitlement_id: Some(best.grant.id.clone()),
                entitlement_expires_at: best.grant.expires_at,
                limit_bytes: best.limit,
                plan: Some(best.plan),
            },
            unknown: Vec::new(),
        };
    }
    let unknown: Vec<String> = current.iter().map(|g| g.plan.clone()).collect();
    let status = if unknown.is_empty() {
        PlanStatus::Fallback
    } else {
        PlanStatus::UnknownPlan
    };
    Resolved {
        plan: fallback(settings, status),
        unknown,
    }
}

/// The fallback plan with `status`; nothing without configured plans.
pub fn fallback(settings: &QuotaSettings, status: PlanStatus) -> SyncedPlan {
    let initial = settings.initial_plan();
    SyncedPlan {
        plan: initial.plan,
        status,
        entitlement_id: None,
        entitlement_expires_at: None,
        limit_bytes: initial.limit_bytes,
    }
}

/// `grant`'s plan if it can apply: a configured plan, or any valid name when no plan is
/// configured (nothing is limited then).
fn candidate<'a>(grant: &'a Entitlement, settings: &QuotaSettings) -> Option<Candidate<'a>> {
    let plan = PlanName::parse(&grant.plan).ok()?;
    if !settings.enforced() {
        return Some(Candidate {
            grant,
            plan,
            limit: None,
        });
    }
    let limit = settings.limit_of(&plan)?;
    Some(Candidate {
        grant,
        plan,
        limit: Some(limit),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quota::PlanLimits;
    use time::macros::datetime;

    const AT: Timestamp = datetime!(2026-12-15 12:00 UTC);
    const TB: u64 = 1 << 40;

    fn settings() -> QuotaSettings {
        let mut settings = QuotaSettings::default();
        for (name, bytes) in [("free", 10 << 30), ("pro", TB), ("team", 5 * TB)] {
            let limits = PlanLimits {
                storage_bytes: bytes,
            };
            settings
                .plans
                .insert(PlanName::parse(name).unwrap(), limits);
        }
        settings
    }

    fn org() -> OrgId {
        OrgId::new("org-a")
    }

    fn grant(id: &str, plan: &str) -> Entitlement {
        Entitlement {
            id: id.into(),
            product_key: "rustdrive".into(),
            plan: plan.into(),
            status: "active".into(),
            organization_id: Some("org-a".into()),
            user_id: None,
            expires_at: None,
            revoked_at: None,
        }
    }

    fn run(grants: &[Entitlement]) -> Resolved {
        resolve(grants, &org(), &settings(), PlanStatus::Entitled, AT)
    }

    fn plan_of(resolved: &Resolved) -> (&str, PlanStatus, Option<u64>) {
        let plan = resolved.plan.plan.as_ref().map_or("", PlanName::as_str);
        (plan, resolved.plan.status, resolved.plan.limit_bytes)
    }

    #[test]
    fn one_current_plan_applies_with_its_entitlement() {
        let mut pro = grant("e1", "pro");
        pro.expires_at = Some(datetime!(2027-01-01 0:00 UTC));
        let resolved = run(&[pro]);
        assert_eq!(plan_of(&resolved), ("pro", PlanStatus::Entitled, Some(TB)));
        assert_eq!(resolved.plan.entitlement_id.as_deref(), Some("e1"));
        assert_eq!(
            resolved.plan.entitlement_expires_at,
            Some(datetime!(2027-01-01 0:00 UTC))
        );
    }

    #[test]
    fn of_two_current_plans_the_larger_wins() {
        let resolved = run(&[grant("e1", "pro"), grant("e2", "team")]);
        assert_eq!(plan_of(&resolved).0, "team");
        assert_eq!(resolved.plan.entitlement_id.as_deref(), Some("e2"));
        let reversed = run(&[grant("e2", "team"), grant("e1", "pro")]);
        assert_eq!(plan_of(&reversed).0, "team");
    }

    #[test]
    fn equal_limits_are_decided_by_plan_name() {
        let mut settings = settings();
        let limits = PlanLimits { storage_bytes: TB };
        settings
            .plans
            .insert(PlanName::parse("pro-2026").unwrap(), limits);
        let grants = [grant("e2", "pro-2026"), grant("e1", "pro")];
        let resolved = resolve(&grants, &org(), &settings, PlanStatus::Entitled, AT);
        assert_eq!(plan_of(&resolved).0, "pro");
    }

    #[test]
    fn revoked_expired_and_personal_grants_fall_back() {
        let mut revoked = grant("e1", "pro");
        revoked.status = "revoked".into();
        revoked.revoked_at = Some(AT);
        let mut expired = grant("e2", "team");
        expired.expires_at = Some(AT);
        let mut personal = grant("e3", "team");
        personal.organization_id = None;
        personal.user_id = Some("u1".into());
        let resolved = run(&[revoked, expired, personal]);
        assert_eq!(
            plan_of(&resolved),
            ("free", PlanStatus::Fallback, Some(10 << 30))
        );
        assert_eq!(resolved.plan.entitlement_id, None);
        assert_eq!(resolved.unknown, Vec::<String>::new());
        assert_eq!(plan_of(&run(&[])).1, PlanStatus::Fallback, "no grant");
    }

    #[test]
    fn only_unknown_plans_fall_back_as_unknown() {
        let resolved = run(&[grant("e1", "enterprise"), grant("e2", "")]);
        assert_eq!(
            plan_of(&resolved),
            ("free", PlanStatus::UnknownPlan, Some(10 << 30))
        );
        assert_eq!(resolved.unknown, ["enterprise", ""]);
        // A known plan beside an unknown one resolves.
        let mixed = run(&[grant("e1", "enterprise"), grant("e2", "pro")]);
        assert_eq!(plan_of(&mixed), ("pro", PlanStatus::Entitled, Some(TB)));
        assert_eq!(mixed.unknown, Vec::<String>::new());
    }

    #[test]
    fn without_configured_plans_nothing_is_limited() {
        let none = QuotaSettings::default();
        let resolved = resolve(
            &[grant("e1", "pro")],
            &org(),
            &none,
            PlanStatus::Operator,
            AT,
        );
        assert_eq!(plan_of(&resolved), ("pro", PlanStatus::Operator, None));
        let empty = resolve(&[], &org(), &none, PlanStatus::Operator, AT);
        assert_eq!(empty.plan.plan, None);
        assert_eq!(empty.plan.limit_bytes, None);
    }
}
