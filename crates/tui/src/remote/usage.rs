//! Storage usage view models (change `quotas-usage-metering`, Q19): the figures of
//! `GET /v1/usage` that the Files status line and Home's usage tile show, and the quota
//! refusal a transfer fails with. Bytes are logical (every stored version at its uploaded
//! size, trash included); pending bytes are unfinished resumable uploads.

use std::fmt;

use crate::screens::browser::human_size;

/// Whose limit a figure or a refusal is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QuotaScope {
    /// The organization's limit (its plan, or an operator override).
    Tenant,
    /// The caller's own cap, set by a tenant admin.
    User,
}

impl QuotaScope {
    /// How a refusal names the scope: `tenant` or `your cap`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Tenant => "tenant",
            Self::User => "your cap",
        }
    }
}

/// One scope's figures.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageFigure {
    pub used: u64,
    pub pending: u64,
    /// `None`: no limit (no cap, or an unlimited organization).
    pub limit: Option<u64>,
    /// `0`, a warning level (80, 95) or 100.
    pub level: u8,
}

impl UsageFigure {
    /// Bytes left under the limit, pending uploads counted as the server does; `None` without one.
    pub fn free(&self) -> Option<u64> {
        self.limit
            .map(|limit| limit.saturating_sub(self.used.saturating_add(self.pending)))
    }

    /// `used` as a whole percentage of the limit, rounded down (over 100 past it).
    pub fn percent(&self) -> Option<u64> {
        let limit = self.limit?;
        if limit == 0 {
            return Some(100);
        }
        u64::try_from(u128::from(self.used) * 100 / u128::from(limit)).ok()
    }

    /// `30.0 GiB of 100.0 GiB (30 %)`, or `4.0 GiB used` without a limit.
    pub fn text(&self) -> String {
        let used = human_size(self.used);
        match (self.limit, self.percent()) {
            (Some(limit), Some(percent)) => {
                format!("{used} of {} ({percent} %)", human_size(limit))
            }
            _ => format!("{used} used"),
        }
    }
}

/// `GET /v1/usage`: the organization's figures and the caller's.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StorageUsage {
    pub tenant: UsageFigure,
    pub caller: UsageFigure,
    /// The organization's plan; `None` before the first sync or without plans.
    pub plan: Option<String>,
    /// Writes past a limit are refused now.
    pub enforced: bool,
}

impl StorageUsage {
    /// The figure that binds the caller first: of their cap and the organization's limit,
    /// the one with less room left. Without either, the caller's own bytes (no limit).
    pub fn tighter(&self) -> (QuotaScope, UsageFigure) {
        let scopes = [
            (QuotaScope::User, self.caller),
            (QuotaScope::Tenant, self.tenant),
        ];
        scopes
            .into_iter()
            .filter_map(|(scope, figure)| figure.free().map(|free| (free, scope, figure)))
            .min_by_key(|(free, ..)| *free)
            .map_or((QuotaScope::User, self.caller), |(_, scope, figure)| {
                (scope, figure)
            })
    }
}

/// A write refused with `507 quota_exceeded`: whose limit, and what was free. The anonymous
/// file-request route sends no figures; an authenticated refusal always does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QuotaRefusal {
    pub scope: Option<QuotaScope>,
    pub free: Option<u64>,
}

impl fmt::Display for QuotaRefusal {
    /// `quota exceeded (tenant): 1.0 GiB free`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("quota exceeded")?;
        if let Some(scope) = self.scope {
            write!(f, " ({})", scope.label())?;
        }
        if let Some(free) = self.free {
            write!(f, ": {} free", human_size(free))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    fn figure(used: u64, limit: Option<u64>) -> UsageFigure {
        UsageFigure {
            used: used * GIB,
            limit: limit.map(|l| l * GIB),
            ..UsageFigure::default()
        }
    }

    #[test]
    fn the_tighter_scope_is_the_one_with_less_room() {
        let usage = |caller, tenant| StorageUsage {
            tenant,
            caller,
            ..StorageUsage::default()
        };
        let no_cap = usage(figure(4, None), figure(30, Some(100)));
        assert_eq!(
            no_cap.tighter(),
            (QuotaScope::Tenant, figure(30, Some(100)))
        );
        let capped = usage(figure(4, Some(10)), figure(30, Some(100)));
        assert_eq!(capped.tighter(), (QuotaScope::User, figure(4, Some(10))));
        let full_tenant = usage(figure(4, Some(10)), figure(99, Some(100)));
        assert_eq!(full_tenant.tighter().0, QuotaScope::Tenant);
        let unlimited = usage(figure(4, None), figure(30, None));
        assert_eq!(unlimited.tighter(), (QuotaScope::User, figure(4, None)));
    }

    #[test]
    fn figures_read_with_and_without_a_limit() {
        assert_eq!(figure(30, Some(100)).text(), "30.0 GiB of 100.0 GiB (30 %)");
        assert_eq!(figure(4, None).text(), "4.0 GiB used");
        assert_eq!(figure(150, Some(100)).percent(), Some(150));
        assert_eq!(figure(150, Some(100)).free(), Some(0));
        assert_eq!(figure(1, Some(0)).percent(), Some(100));
    }

    #[test]
    fn a_refusal_names_the_scope_and_the_free_space() {
        let refusal = QuotaRefusal {
            scope: Some(QuotaScope::Tenant),
            free: Some(GIB),
        };
        assert_eq!(refusal.to_string(), "quota exceeded (tenant): 1.0 GiB free");
        let cap = QuotaRefusal {
            scope: Some(QuotaScope::User),
            free: Some(0),
        };
        assert_eq!(cap.to_string(), "quota exceeded (your cap): 0 B free");
        assert_eq!(QuotaRefusal::default().to_string(), "quota exceeded");
    }
}
