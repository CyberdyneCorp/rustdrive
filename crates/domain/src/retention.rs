//! Retention policies (change `retention-legal-hold-worm`, decisions R2 to R4).
//!
//! A policy belongs to a scope: the tenant or a folder (a drive's is its root folder's). Each of
//! its rules may be unset. An item follows, rule by rule, the nearest policy above it that sets
//! the rule, then the tenant's, then the installation's behavior: the configured trash period,
//! and no version pruning. A version is due for pruning only when every rule in force says so.

use crate::Timestamp;
use crate::error::DomainError;
use crate::ids::{NodeId, PolicyId, SubjectId, TenantId};

/// How long an item stays in the trash before the purge deletes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TrashPeriod {
    Days(u32),
    /// Never purged.
    Forever,
}

/// What a policy belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PolicyScope {
    Tenant,
    /// A folder and what is below it; a drive is its root folder.
    Folder(NodeId),
}

impl PolicyScope {
    /// The folder; `None` for the tenant.
    pub fn folder(self) -> Option<NodeId> {
        match self {
            PolicyScope::Tenant => None,
            PolicyScope::Folder(node) => Some(node),
        }
    }
}

/// A policy's rules; `None` inherits the rule from the next scope up. All `None` is how a policy
/// is removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PolicyRules {
    pub trash: Option<TrashPeriod>,
    /// The newest versions kept, the current one included.
    pub version_keep_last: Option<u32>,
    /// Days a version is kept after it stopped being current.
    pub version_keep_days: Option<u32>,
}

impl PolicyRules {
    pub const MAX_TRASH_DAYS: u32 = 3650;
    pub const MAX_VERSION_DAYS: u32 = 36_500;
    /// The largest version count a policy may name (what the database column holds).
    pub const MAX_VERSIONS: u32 = i32::MAX.unsigned_abs();

    /// Whether no rule is set: the scope has no policy of its own.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Fails when a rule is out of its bounds.
    pub fn ensure_valid(&self) -> Result<(), DomainError> {
        let trash = match self.trash {
            Some(TrashPeriod::Days(days)) => Some(days),
            Some(TrashPeriod::Forever) | None => None,
        };
        if !within(trash, Self::MAX_TRASH_DAYS) {
            return Err(DomainError::InvalidRetentionPolicy(
                "the trash period is 1 to 3650 days, or forever",
            ));
        }
        if !within(self.version_keep_last, Self::MAX_VERSIONS) {
            return Err(DomainError::InvalidRetentionPolicy(
                "at least 1 version is kept",
            ));
        }
        if !within(self.version_keep_days, Self::MAX_VERSION_DAYS) {
            return Err(DomainError::InvalidRetentionPolicy(
                "versions are kept for 1 to 36500 days",
            ));
        }
        Ok(())
    }
}

fn within(value: Option<u32>, max: u32) -> bool {
    value.is_none_or(|v| (1..=max).contains(&v))
}

/// One stored revision of a scope's policy (`retention_policies`): its history, and the way a
/// change waits for its time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyRevision {
    pub id: PolicyId,
    pub tenant: TenantId,
    pub scope: PolicyScope,
    /// 1, 2, ... per scope.
    pub revision: u32,
    pub rules: PolicyRules,
    pub effective_at: Timestamp,
    pub created_by: SubjectId,
    pub created_at: Timestamp,
}

/// The rules of one scope on the way from an item up to its tenant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopedRules {
    pub scope: PolicyScope,
    pub rules: PolicyRules,
}

/// Where an effective value comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuleSource {
    Policy(PolicyScope),
    /// The installation's configuration.
    Installation,
}

/// A value and the policy it comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sourced<T> {
    pub value: T,
    pub source: RuleSource,
}

/// The rules an item follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectivePolicy {
    pub trash: Sourced<TrashPeriod>,
    /// `None`: no rule; with both version rules unset versions are never pruned.
    pub version_keep_last: Option<Sourced<u32>>,
    pub version_keep_days: Option<Sourced<u32>>,
}

impl EffectivePolicy {
    /// Resolves the rules of an item: `chain` holds the policies above it, nearest first, the
    /// tenant's last; `installation` is the configured trash period.
    pub fn resolve(chain: &[ScopedRules], installation: TrashPeriod) -> Self {
        Self {
            trash: nearest(chain, |r| r.trash).unwrap_or(Sourced {
                value: installation,
                source: RuleSource::Installation,
            }),
            version_keep_last: nearest(chain, |r| r.version_keep_last),
            version_keep_days: nearest(chain, |r| r.version_keep_days),
        }
    }

    /// Whether following `after` instead of `self` can delete anything sooner.
    pub fn is_shortened_by(&self, after: &EffectivePolicy) -> bool {
        after.trash.value < self.trash.value || prunes_more(self, after)
    }
}

fn nearest<T>(
    chain: &[ScopedRules],
    rule: impl Fn(&PolicyRules) -> Option<T>,
) -> Option<Sourced<T>> {
    chain.iter().find_map(|scoped| {
        rule(&scoped.rules).map(|value| Sourced {
            value,
            source: RuleSource::Policy(scoped.scope),
        })
    })
}

/// What the version rules keep: the newest `.0` versions, and those replaced at most `.1` days
/// ago. A missing rule keeps nothing by itself; `None` without any rule: everything is kept.
fn kept_versions(policy: &EffectivePolicy) -> Option<(u32, u32)> {
    let (last, days) = (policy.version_keep_last, policy.version_keep_days);
    if last.is_none() && days.is_none() {
        return None;
    }
    Some((last.map_or(0, |l| l.value), days.map_or(0, |d| d.value)))
}

fn prunes_more(before: &EffectivePolicy, after: &EffectivePolicy) -> bool {
    match (kept_versions(before), kept_versions(after)) {
        (_, None) => false,
        (None, Some(_)) => true,
        (Some((last, days)), Some((new_last, new_days))) => new_last < last || new_days < days,
    }
}

/// The policies around a changed scope for one scope at or below it, nearest first on each side.
///
/// For the changed scope itself `below` is empty; for a folder under it that has a policy of its
/// own, `below` holds that policy and any between the two.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Surroundings {
    pub below: Vec<ScopedRules>,
    pub above: Vec<ScopedRules>,
}

/// A change of one scope's rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PolicyChange {
    pub scope: PolicyScope,
    pub old: PolicyRules,
    pub new: PolicyRules,
}

impl PolicyChange {
    /// Whether the change can delete content sooner anywhere, so that it needs a preview and a
    /// delay (R3). `affected` lists the changed scope and every scope below it with a policy:
    /// since rules are inherited one by one, removing a rule can be a lengthening for the scope
    /// itself and a shortening below it (a folder keeping its 5 newest versions and inheriting
    /// "30 days" loses the 30 days).
    pub fn is_shortening(&self, affected: &[Surroundings], installation: TrashPeriod) -> bool {
        affected.iter().any(|around| {
            let with = |rules: PolicyRules| {
                let own = ScopedRules {
                    scope: self.scope,
                    rules,
                };
                let chain: Vec<ScopedRules> = around
                    .below
                    .iter()
                    .copied()
                    .chain([own])
                    .chain(around.above.iter().copied())
                    .collect();
                EffectivePolicy::resolve(&chain, installation)
            };
            with(self.old).is_shortened_by(&with(self.new))
        })
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::TrashPeriod::{Days, Forever};
    use super::*;

    const INSTALLATION: TrashPeriod = Days(30);

    fn folder(n: u128) -> PolicyScope {
        PolicyScope::Folder(NodeId::from_uuid(Uuid::from_u128(n)))
    }

    fn rules(trash: Option<TrashPeriod>, last: Option<u32>, days: Option<u32>) -> PolicyRules {
        PolicyRules {
            trash,
            version_keep_last: last,
            version_keep_days: days,
        }
    }

    fn scoped(scope: PolicyScope, rules: PolicyRules) -> ScopedRules {
        ScopedRules { scope, rules }
    }

    /// The effective values, without their sources.
    fn values(chain: &[ScopedRules]) -> (TrashPeriod, Option<u32>, Option<u32>) {
        let e = EffectivePolicy::resolve(chain, INSTALLATION);
        (
            e.trash.value,
            e.version_keep_last.map(|v| v.value),
            e.version_keep_days.map(|v| v.value),
        )
    }

    #[test]
    fn the_nearest_policy_that_sets_a_rule_wins_rule_by_rule() {
        let tenant = |r| scoped(PolicyScope::Tenant, r);
        let (outer, inner) = (folder(1), folder(2));
        let cases = [
            ("no policy", vec![], (Days(30), None, None)),
            (
                "the tenant's",
                vec![tenant(rules(Some(Days(60)), Some(10), None))],
                (Days(60), Some(10), None),
            ),
            (
                "a folder overrides the tenant",
                vec![
                    scoped(inner, rules(Some(Days(365)), None, None)),
                    tenant(rules(Some(Days(30)), None, None)),
                ],
                (Days(365), None, None),
            ),
            (
                "a nearer folder may keep less",
                vec![
                    scoped(inner, rules(Some(Days(7)), None, None)),
                    scoped(outer, rules(Some(Forever), None, None)),
                ],
                (Days(7), None, None),
            ),
            (
                "rules inherit separately",
                vec![
                    scoped(inner, rules(None, Some(5), None)),
                    scoped(outer, rules(None, Some(50), Some(90))),
                    tenant(rules(Some(Days(45)), None, Some(1))),
                ],
                (Days(45), Some(5), Some(90)),
            ),
            (
                "an empty policy inherits everything",
                vec![
                    scoped(inner, PolicyRules::default()),
                    tenant(rules(Some(Forever), Some(3), Some(4))),
                ],
                (Forever, Some(3), Some(4)),
            ),
        ];
        for (name, chain, expected) in cases {
            assert_eq!(values(&chain), expected, "{name}");
        }
    }

    #[test]
    fn each_effective_value_names_its_source() {
        let chain = [
            scoped(folder(2), rules(None, Some(5), None)),
            scoped(PolicyScope::Tenant, rules(None, None, Some(90))),
        ];
        let e = EffectivePolicy::resolve(&chain, INSTALLATION);
        assert_eq!(e.trash.source, RuleSource::Installation);
        assert_eq!(
            e.version_keep_last.unwrap().source,
            RuleSource::Policy(folder(2))
        );
        assert_eq!(
            e.version_keep_days.unwrap().source,
            RuleSource::Policy(PolicyScope::Tenant)
        );
    }

    /// The change of the tenant's policy alone.
    fn shortens(old: PolicyRules, new: PolicyRules) -> bool {
        let change = PolicyChange {
            scope: PolicyScope::Tenant,
            old,
            new,
        };
        change.is_shortening(&[Surroundings::default()], INSTALLATION)
    }

    #[test]
    fn a_change_that_can_delete_sooner_is_a_shortening() {
        let none = PolicyRules::default();
        let trash = |t| rules(Some(t), None, None);
        let cases = [
            ("nothing changes", none, none, false),
            ("30 to 7 days", trash(Days(30)), trash(Days(7)), true),
            ("7 to 30 days", trash(Days(7)), trash(Days(30)), false),
            ("below the installation's", none, trash(Days(29)), true),
            ("the installation's", none, trash(Days(30)), false),
            (
                "back to the installation's",
                trash(Days(60)),
                trash(Days(30)),
                true,
            ),
            ("removed, was longer", trash(Forever), none, true),
            ("removed, was shorter", trash(Days(5)), none, false),
            ("to forever", trash(Days(3650)), trash(Forever), false),
            ("from forever", trash(Forever), trash(Days(3650)), true),
            ("a first count", none, rules(None, Some(1000), None), true),
            ("a first age", none, rules(None, None, Some(1000)), true),
            (
                "fewer versions",
                rules(None, Some(10), None),
                rules(None, Some(9), None),
                true,
            ),
            (
                "more versions",
                rules(None, Some(10), None),
                rules(None, Some(11), None),
                false,
            ),
            (
                "an age added to a count keeps more",
                rules(None, Some(10), None),
                rules(None, Some(10), Some(30)),
                false,
            ),
            (
                "an age taken from a count keeps less",
                rules(None, Some(10), Some(30)),
                rules(None, Some(10), None),
                true,
            ),
            (
                "a count replaced by an age",
                rules(None, Some(10), None),
                rules(None, None, Some(30)),
                true,
            ),
            (
                "the last version rule removed",
                rules(None, None, Some(30)),
                none,
                false,
            ),
            (
                "one longer, one shorter",
                rules(Some(Days(30)), Some(10), None),
                rules(Some(Days(90)), Some(5), None),
                true,
            ),
        ];
        for (name, old, new, expected) in cases {
            assert_eq!(shortens(old, new), expected, "{name}");
        }
    }

    #[test]
    fn a_change_is_judged_against_what_surrounds_it() {
        let change = PolicyChange {
            scope: folder(1),
            old: rules(None, None, Some(30)),
            new: PolicyRules::default(),
        };
        let itself = Surroundings::default();
        assert!(
            !change.is_shortening(std::slice::from_ref(&itself), INSTALLATION),
            "without a rule nothing is pruned"
        );
        let below = Surroundings {
            below: vec![scoped(folder(2), rules(None, Some(5), None))],
            above: vec![],
        };
        assert!(
            change.is_shortening(&[itself, below], INSTALLATION),
            "the folder below keeps its 5 newest and loses the inherited 30 days"
        );
        let inherits_more = Surroundings {
            below: vec![],
            above: vec![scoped(PolicyScope::Tenant, rules(None, None, Some(90)))],
        };
        assert!(!change.is_shortening(&[inherits_more], INSTALLATION));
        let inherits_less = Surroundings {
            below: vec![],
            above: vec![scoped(PolicyScope::Tenant, rules(None, None, Some(7)))],
        };
        assert!(change.is_shortening(&[inherits_less], INSTALLATION));
        let overridden = Surroundings {
            below: vec![scoped(folder(2), rules(None, None, Some(60)))],
            above: vec![scoped(PolicyScope::Tenant, rules(None, None, Some(7)))],
        };
        assert!(
            !change.is_shortening(&[overridden], INSTALLATION),
            "a folder with its own rule is unaffected"
        );
    }

    #[test]
    fn rules_outside_their_bounds_are_refused() {
        let ok = [
            PolicyRules::default(),
            rules(Some(Days(1)), Some(1), Some(1)),
            rules(
                Some(Days(3650)),
                Some(i32::MAX.unsigned_abs()),
                Some(36_500),
            ),
            rules(Some(Forever), None, None),
        ];
        for r in ok {
            assert_eq!(r.ensure_valid(), Ok(()), "{r:?}");
        }
        let bad = [
            rules(Some(Days(0)), None, None),
            rules(Some(Days(3651)), None, None),
            rules(None, Some(0), None),
            rules(None, Some(u32::MAX), None),
            rules(None, None, Some(0)),
            rules(None, None, Some(36_501)),
        ];
        for r in bad {
            assert!(r.ensure_valid().is_err(), "{r:?}");
        }
        assert!(PolicyRules::default().is_empty());
        assert!(!rules(Some(Forever), None, None).is_empty());
    }
}
