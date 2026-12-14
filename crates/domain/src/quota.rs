//! Storage quotas (change `quotas-usage-metering`, decisions Q1, Q8, Q13 and Q16).
//!
//! A tenant's plan names its storage limit; an operator override replaces it; a tenant admin
//! may cap one user. What counts is every stored version at its logical (plaintext,
//! pre-deduplication) size, plus the declared length of unfinished resumable uploads
//! (reservations). A level per scope (tenant, user) follows the committed bytes against the
//! limit: it rises as soon as a threshold is crossed and falls only once usage dropped the
//! hysteresis margin below it, so usage hovering at a threshold writes one event.

use std::fmt;

use crate::event::EventKind;
use crate::ipfs::wire_enum;

/// A plan name as Pyloros' entitlement `plan` carries it: `^[a-z0-9][a-z0-9_.-]{0,63}$`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PlanName(String);

/// A plan name that breaks the syntax.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "a plan name is 1 to 64 characters of a-z, 0-9, '_', '.' and '-', starting with a-z or 0-9"
)]
pub struct InvalidPlanName;

impl PlanName {
    pub const MAX_LEN: usize = 64;

    pub fn parse(name: &str) -> Result<Self, InvalidPlanName> {
        let mut bytes = name.bytes();
        let first_ok = bytes
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        let rest_ok = bytes.all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        });
        if first_ok && rest_ok && name.len() <= Self::MAX_LEN {
            Ok(Self(name.to_owned()))
        } else {
            Err(InvalidPlanName)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PlanName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

wire_enum! {
    /// How the tenant's cached plan was resolved (`tenant_quotas.plan_status`, Q2, Q4, Q6).
    PlanStatus {
        /// A current organization entitlement named a configured plan.
        Entitled => "entitled",
        /// An operator recorded the plan (`quotas.plan_source = "operator"`).
        Operator => "operator",
        /// No current entitlement (or never synced): the fallback plan.
        Fallback => "fallback",
        /// Current entitlements named only plans missing from the plan table.
        UnknownPlan => "unknown_plan",
        /// Pyloros refused the sync's credential; the cached plan stands.
        Unauthorized => "unauthorized",
    }
}

/// Whose figure a limit applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum QuotaScope {
    /// The tenant's limit (plan or override).
    Tenant,
    /// One user's cap.
    User,
}

impl QuotaScope {
    pub fn as_str(self) -> &'static str {
        match self {
            QuotaScope::Tenant => "tenant",
            QuotaScope::User => "user",
        }
    }
}

impl fmt::Display for QuotaScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A usage level in percent of the limit: `0` (below the first warning), a warning threshold
/// (`80`, `95` by default) or `100` (at or over the limit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Level(u8);

impl Level {
    pub const NONE: Level = Level(0);
    pub const EXCEEDED: Level = Level(100);

    /// The stored level `percent`, clamped to 100.
    pub fn from_percent(percent: u8) -> Self {
        Self(percent.min(100))
    }

    pub fn percent(self) -> u8 {
        self.0
    }
}

/// The warning thresholds and the hysteresis margin (`quotas.warning_levels`,
/// `quotas.hysteresis_percent`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LevelPolicy {
    /// Ascending, each in `1..=99`.
    warnings: Vec<u8>,
    hysteresis: u8,
}

/// A level policy the configuration cannot hold.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidLevelPolicy {
    #[error("warning levels are strictly ascending percentages between 1 and 99")]
    Warnings,
    #[error("the hysteresis is at most 20 percentage points, below the lowest warning level")]
    Hysteresis,
}

impl Default for LevelPolicy {
    fn default() -> Self {
        Self {
            warnings: vec![80, 95],
            hysteresis: 2,
        }
    }
}

impl LevelPolicy {
    /// Largest accepted hysteresis, in percentage points.
    pub const MAX_HYSTERESIS: u8 = 20;

    pub fn new(warnings: Vec<u8>, hysteresis: u8) -> Result<Self, InvalidLevelPolicy> {
        let in_range = warnings.iter().all(|w| (1..=99).contains(w));
        let ascending = warnings.windows(2).all(|w| w[0] < w[1]);
        if !in_range || !ascending {
            return Err(InvalidLevelPolicy::Warnings);
        }
        let lowest = warnings.first().copied().unwrap_or(100);
        if hysteresis > Self::MAX_HYSTERESIS || hysteresis >= lowest {
            return Err(InvalidLevelPolicy::Hysteresis);
        }
        Ok(Self {
            warnings,
            hysteresis,
        })
    }

    pub fn warnings(&self) -> &[u8] {
        &self.warnings
    }

    pub fn hysteresis(&self) -> u8 {
        self.hysteresis
    }

    /// The thresholds a level can take besides `0`: the warnings, then `100`.
    fn thresholds(&self) -> impl Iterator<Item = u8> + '_ {
        self.warnings.iter().copied().chain(std::iter::once(100))
    }

    /// The level of `used` bytes against `limit`, coming from `previous`: the highest
    /// threshold reached when that is above `previous`; otherwise `previous` until usage falls
    /// the hysteresis margin below it, then the highest threshold usage is still within the
    /// margin of (`0` below them all).
    pub fn next(&self, previous: Level, used: u64, limit: u64) -> Level {
        // `used / limit >= percent / 100`, exactly.
        let reached =
            |percent: u8| u128::from(used) * 100 >= u128::from(percent) * u128::from(limit);
        let risen = self.thresholds().filter(|t| reached(*t)).max().unwrap_or(0);
        if risen > previous.0 {
            return Level(risen);
        }
        let held = self
            .thresholds()
            .filter(|t| reached(t.saturating_sub(self.hysteresis)))
            .max()
            .unwrap_or(0);
        Level(held.min(previous.0))
    }
}

/// The event a level change writes: a rise is `quota.warning` (a warning level) or
/// `quota.exceeded` (100), a fall to `0` is `quota.cleared`, a fall between warning levels and
/// no change write none.
pub fn level_event(previous: Level, next: Level) -> Option<EventKind> {
    if next > previous {
        return Some(if next == Level::EXCEEDED {
            EventKind::QuotaExceeded
        } else {
            EventKind::QuotaWarning
        });
    }
    (next < previous && next == Level::NONE).then_some(EventKind::QuotaCleared)
}

/// Why an operation that adds bytes was refused (`quota_exceeded`, Q16): the scope whose limit
/// it would exceed, that limit, the bytes the scope holds now (stored plus reserved) and the
/// bytes the operation needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refusal {
    pub scope: QuotaScope,
    pub limit_bytes: u64,
    pub used_bytes: u64,
    pub required_bytes: u64,
}

impl Refusal {
    /// The bytes still free in the scope.
    pub fn free_bytes(&self) -> u64 {
        self.limit_bytes.saturating_sub(self.used_bytes)
    }
}

/// Whether `required` more bytes fit: `used + required <= limit`; no limit always fits.
pub fn fits(limit: Option<u64>, used: u64, required: u64) -> bool {
    limit.is_none_or(|limit| u128::from(used) + u128::from(required) <= u128::from(limit))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;

    fn policy() -> LevelPolicy {
        LevelPolicy::default()
    }

    /// `percent` (in tenths) of a 1000-byte limit.
    fn at(previous: Level, tenths: u64) -> Level {
        policy().next(previous, tenths, 1000)
    }

    #[test]
    fn plan_names_follow_the_entitlement_syntax() {
        for ok in ["free", "pro", "team-2", "a", "0.plan_x", &"a".repeat(64)] {
            assert!(PlanName::parse(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "Pro",
            "-pro",
            "_x",
            ".x",
            "pro plan",
            "pró",
            &"a".repeat(65),
        ] {
            assert_eq!(PlanName::parse(bad), Err(InvalidPlanName), "{bad}");
        }
    }

    #[test]
    fn crossing_80_percent_rises_once() {
        let first = at(Level::NONE, 790);
        assert_eq!(first, Level::NONE);
        let next = at(first, 810);
        assert_eq!(next.percent(), 80);
        assert_eq!(level_event(first, next), Some(EventKind::QuotaWarning));
        assert_eq!(at(Level::NONE, 950).percent(), 95);
        assert_eq!(at(Level::NONE, 1000), Level::EXCEEDED);
        assert_eq!(at(Level::NONE, 1500), Level::EXCEEDED);
        assert_eq!(
            level_event(Level::NONE, Level::EXCEEDED),
            Some(EventKind::QuotaExceeded)
        );
    }

    #[test]
    fn hovering_at_a_threshold_writes_one_event() {
        let mut level = Level::NONE;
        let mut events = Vec::new();
        for tenths in [795, 805, 795, 805, 795, 805] {
            let next = at(level, tenths);
            events.extend(level_event(level, next));
            level = next;
        }
        assert_eq!(events, [EventKind::QuotaWarning]);
        assert_eq!(level.percent(), 80);
    }

    #[test]
    fn a_level_falls_only_past_the_margin() {
        let at_80 = Level::from_percent(80);
        assert_eq!(at(at_80, 781), at_80, "within 2 points");
        assert_eq!(at(at_80, 780), at_80, "exactly 78 % is still within");
        let cleared = at(at_80, 779);
        assert_eq!(cleared, Level::NONE);
        assert_eq!(level_event(at_80, cleared), Some(EventKind::QuotaCleared));
        // It rises again only at 80 %.
        assert_eq!(at(cleared, 799), Level::NONE);
        assert_eq!(at(cleared, 800).percent(), 80);
    }

    #[test]
    fn a_fall_between_warnings_is_silent() {
        let at_95 = Level::from_percent(95);
        let fell = at(at_95, 900);
        assert_eq!(fell.percent(), 80);
        assert_eq!(level_event(at_95, fell), None);
        let exceeded = Level::EXCEEDED;
        assert_eq!(at(exceeded, 985), exceeded, "within the margin of 100 %");
        let to_95 = at(exceeded, 970);
        assert_eq!(to_95.percent(), 95);
        assert_eq!(level_event(exceeded, to_95), None);
        // Emptying the trash from 96 % to 60 % clears at once.
        let cleared = at(at_95, 600);
        assert_eq!(level_event(at_95, cleared), Some(EventKind::QuotaCleared));
    }

    #[test]
    fn large_figures_compare_exactly() {
        let limit = 1024 * 1024 * GIB;
        assert_eq!(policy().next(Level::NONE, limit - 1, limit).percent(), 95);
        assert_eq!(policy().next(Level::NONE, limit, limit), Level::EXCEEDED);
        assert_eq!(
            policy().next(Level::NONE, u64::MAX, u64::MAX),
            Level::EXCEEDED
        );
        assert_eq!(
            policy().next(Level::NONE, 0, 0),
            Level::EXCEEDED,
            "nothing fits"
        );
    }

    #[test]
    fn policies_are_checked() {
        assert!(LevelPolicy::new(vec![80, 95], 2).is_ok());
        assert!(LevelPolicy::new(Vec::new(), 2).is_ok(), "only 100 %");
        assert_eq!(
            LevelPolicy::new(vec![95, 80], 2),
            Err(InvalidLevelPolicy::Warnings)
        );
        assert_eq!(
            LevelPolicy::new(vec![0, 80], 2),
            Err(InvalidLevelPolicy::Warnings)
        );
        assert_eq!(
            LevelPolicy::new(vec![80, 100], 2),
            Err(InvalidLevelPolicy::Warnings)
        );
        assert_eq!(
            LevelPolicy::new(vec![80], 21),
            Err(InvalidLevelPolicy::Hysteresis)
        );
        assert_eq!(
            LevelPolicy::new(vec![2, 50], 2),
            Err(InvalidLevelPolicy::Hysteresis)
        );
    }

    #[test]
    fn fits_compares_without_overflow() {
        assert!(fits(None, u64::MAX, u64::MAX));
        assert!(fits(Some(10), 4, 6));
        assert!(!fits(Some(10), 4, 7));
        assert!(!fits(Some(u64::MAX), u64::MAX, 1));
        let refusal = Refusal {
            scope: QuotaScope::User,
            limit_bytes: 10,
            used_bytes: 12,
            required_bytes: 1,
        };
        assert_eq!(refusal.free_bytes(), 0);
        assert_eq!(QuotaScope::Tenant.as_str(), "tenant");
        assert_eq!(QuotaScope::User.to_string(), "user");
    }
}
