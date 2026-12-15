//! The fake's storage usage: the figures `usage` answers (none until a test or the demo sets
//! them), the quota check of a new upload, and the bytes a finished upload adds. Levels follow
//! the default thresholds (80, 95, 100) without the server's hysteresis.

use super::{Call, FakeRemote, Inner};
use crate::remote::{
    QuotaRefusal, QuotaScope, RemoteError, RemoteResult, StorageUsage, UsageFigure,
};

impl FakeRemote {
    /// Sets the figures `usage` answers and the limits new uploads are checked against.
    pub fn set_usage(&self, usage: StorageUsage) {
        self.lock().usage = Some(usage);
    }

    /// The figures as the fake holds them (tests).
    pub fn stored_usage(&self) -> Option<StorageUsage> {
        self.lock().usage.clone()
    }

    pub(super) fn read_usage(&self) -> RemoteResult<StorageUsage> {
        let inner = self.begin(Call::Usage)?;
        inner.usage.clone().ok_or(RemoteError::NotFound)
    }
}

/// The refusal of a new upload of `size` bytes, as the server's reservation refuses it: the
/// organization's limit first, then the caller's cap.
pub(super) fn refusal(inner: &Inner, size: u64) -> Option<RemoteError> {
    let usage = inner.usage.as_ref().filter(|u| u.enforced)?;
    let scopes = [
        (QuotaScope::Tenant, usage.tenant),
        (QuotaScope::User, usage.caller),
    ];
    scopes.into_iter().find_map(|(scope, figure)| {
        let free = figure.free()?;
        (size > free).then_some(RemoteError::QuotaExceeded(QuotaRefusal {
            scope: Some(scope),
            free: Some(free),
        }))
    })
}

/// A finished upload of `size` bytes counts for the organization and the caller.
pub(super) fn charge(inner: &mut Inner, size: u64) {
    if let Some(usage) = inner.usage.as_mut() {
        add(&mut usage.tenant, size);
        add(&mut usage.caller, size);
    }
}

fn add(figure: &mut UsageFigure, size: u64) {
    figure.used = figure.used.saturating_add(size);
    figure.level = level_of(figure);
}

/// The level of `figure`: 0, 80, 95 or 100.
pub(crate) fn level_of(figure: &UsageFigure) -> u8 {
    match figure.percent() {
        Some(100..) => 100,
        Some(95..) => 95,
        Some(80..) => 80,
        _ => 0,
    }
}
