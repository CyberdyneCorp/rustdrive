//! Arweave archives of file versions and anchors of audit checkpoints (phase 6, decisions C2,
//! C10, C13 and C20).
//!
//! Every data item is signed by the one installation wallet (C11); tenants never see or supply
//! a key. A full archive carries the stored ciphertext; an anchor-only archive carries the
//! plaintext SHA-256, size, MIME type and time, and no file bytes.

use std::fmt;

use crate::Timestamp;
use crate::error::DomainError;
use crate::ids::{ArchiveId, BlobId, NodeId, SubjectId, TenantId, VersionId};
use crate::ipfs::wire_enum;

/// An amount of AR in winston (10^-12 AR). Credits, costs and the ledger use it; never negative.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Winston(u64);

impl Winston {
    pub const ZERO: Winston = Winston(0);

    pub const fn new(winston: u64) -> Self {
        Self(winston)
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    /// `None` on overflow.
    pub fn checked_add(self, other: Winston) -> Option<Winston> {
        self.0.checked_add(other.0).map(Winston)
    }

    /// `None` when `other` is larger: a balance never goes below zero.
    pub fn checked_sub(self, other: Winston) -> Option<Winston> {
        self.0.checked_sub(other.0).map(Winston)
    }

    /// The estimate charged for a price: `self` plus `percent`, rounded up so the margin is
    /// never lost to rounding (`arweave.price_margin_percent`, decision C12). Saturates.
    #[must_use]
    pub fn with_margin(self, percent: u32) -> Winston {
        let total = u128::from(self.0) * (100 + u128::from(percent));
        let charged = total.div_ceil(100);
        Winston(u64::try_from(charged).unwrap_or(u64::MAX))
    }

    /// Parses the decimal string Arweave gateways answer `GET /price/{bytes}` with.
    pub fn parse(value: &str) -> Result<Self, DomainError> {
        let digits = !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit());
        match value.parse::<u64>() {
            Ok(n) if digits => Ok(Winston(n)),
            _ => Err(DomainError::InvalidAmount),
        }
    }
}

impl fmt::Display for Winston {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// An Arweave transaction or data-item ID: 32 bytes in unpadded base64url (43 characters).
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ArweaveId(String);

impl ArweaveId {
    pub const CHARS: usize = 43;

    pub fn parse(value: impl Into<String>) -> Result<Self, DomainError> {
        let value = value.into();
        let base64url = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
        if value.len() == Self::CHARS && value.bytes().all(base64url) {
            Ok(Self(value))
        } else {
            Err(DomainError::InvalidArweaveId)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ArweaveId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for ArweaveId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ArweaveId({})", self.0)
    }
}

wire_enum! {
    /// What an archive uploads (`mode` of `POST /v1/files/{fileId}/arweave`).
    ArchiveMode {
        /// The version's ciphertext with `Encrypted: true` tags.
        Full => "full",
        /// Proof of existence: `{sha256, size, mimeType, at}` of the plaintext, no file bytes.
        Anchor => "anchor",
    }
}

wire_enum! {
    /// Where one archive stands (`arweave_archives.state`).
    ArchiveState {
        /// Confirmed by the caller; `arweave.upload` is queued or running.
        Pending => "pending",
        /// Handed to the bundler or gateway; `arweave.poll` tracks confirmations.
        Submitted => "submitted",
        /// Reached `arweave.confirmations`; the reservation is settled.
        Confirmed => "confirmed",
        /// Never confirmed in the window, or refused; the reservation is refunded.
        Failed => "failed",
    }
}

/// One file version's Arweave archive (`arweave_archives`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArweaveArchive {
    pub id: ArchiveId,
    pub tenant: TenantId,
    pub node: NodeId,
    pub version: VersionId,
    /// No foreign key, as for pins (decision C2).
    pub blob: BlobId,
    pub mode: ArchiveMode,
    pub state: ArchiveState,
    /// The estimate reserved from the tenant's credits.
    pub cost: Winston,
    pub item_id: Option<ArweaveId>,
    /// The layer-1 transaction that carries the item (its bundle).
    pub bundle_tx: Option<ArweaveId>,
    pub confirmations: u32,
    pub requested_by: SubjectId,
    pub failed_reason: Option<String>,
    pub created_at: Timestamp,
    pub submitted_at: Option<Timestamp>,
    pub updated_at: Timestamp,
}

wire_enum! {
    /// Where one checkpoint anchor stands (`audit_anchors.state`, decision C13).
    AnchorState {
        Pending => "pending",
        Submitted => "submitted",
        Confirmed => "confirmed",
        Failed => "failed",
        /// The tenant had no credits for it; the next interval tries again.
        SkippedNoCredits => "skipped_no_credits",
    }
}

/// The anchor of one signed audit checkpoint (`audit_anchors`). Verification never trusts
/// these rows: it finds anchors on the gateway by tags and owner (decision C14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditAnchor {
    pub tenant: TenantId,
    pub checkpoint_seq: i64,
    pub state: AnchorState,
    pub item_id: Option<ArweaveId>,
    pub bundle_tx: Option<ArweaveId>,
    pub cost: Winston,
    pub submitted_at: Option<Timestamp>,
    pub confirmed_at: Option<Timestamp>,
}

/// A tenant's checkpoint-anchoring setting (`audit_anchoring`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchoringSettings {
    pub tenant: TenantId,
    pub enabled: bool,
    pub interval_minutes: u32,
    pub updated_by: Option<SubjectId>,
    pub updated_at: Option<Timestamp>,
}

impl AnchoringSettings {
    /// Minutes between anchors when a tenant sets none.
    pub const DEFAULT_INTERVAL_MINUTES: u32 = 60;
    /// The shortest interval allowed: each anchor costs an upload.
    pub const MIN_INTERVAL_MINUTES: u32 = 15;
    /// One week.
    pub const MAX_INTERVAL_MINUTES: u32 = 7 * 24 * 60;

    /// Anchoring off, the default interval: a tenant that never changed the setting.
    pub fn disabled(tenant: TenantId) -> Self {
        Self {
            tenant,
            enabled: false,
            interval_minutes: Self::DEFAULT_INTERVAL_MINUTES,
            updated_by: None,
            updated_at: None,
        }
    }

    /// Checks an interval a tenant admin asked for.
    pub fn check_interval(minutes: u32) -> Result<u32, DomainError> {
        if (Self::MIN_INTERVAL_MINUTES..=Self::MAX_INTERVAL_MINUTES).contains(&minutes) {
            Ok(minutes)
        } else {
            Err(DomainError::InvalidAnchoringInterval {
                min: Self::MIN_INTERVAL_MINUTES,
                max: Self::MAX_INTERVAL_MINUTES,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn winston_never_goes_negative_or_overflows() {
        let ten = Winston::new(10);
        assert_eq!(ten.checked_sub(Winston::new(11)), None);
        assert_eq!(ten.checked_sub(Winston::new(4)), Some(Winston::new(6)));
        assert_eq!(Winston::new(u64::MAX).checked_add(ten), None);
        assert_eq!(ten.checked_add(ten), Some(Winston::new(20)));
    }

    #[test]
    fn the_margin_rounds_up_and_saturates() {
        assert_eq!(Winston::new(1000).with_margin(10), Winston::new(1100));
        assert_eq!(Winston::new(1).with_margin(10), Winston::new(2));
        assert_eq!(Winston::new(7).with_margin(0), Winston::new(7));
        assert_eq!(Winston::ZERO.with_margin(10), Winston::ZERO);
        assert_eq!(Winston::new(u64::MAX).with_margin(10).get(), u64::MAX);
    }

    #[test]
    fn winston_parses_gateway_prices_only() {
        assert_eq!(Winston::parse("123456789"), Ok(Winston::new(123_456_789)));
        for bad in ["", "-1", "+1", "1.5", " 1", "18446744073709551616"] {
            assert_eq!(
                Winston::parse(bad),
                Err(DomainError::InvalidAmount),
                "{bad}"
            );
        }
        assert_eq!(Winston::new(42).to_string(), "42");
    }

    #[test]
    fn arweave_ids_are_43_base64url_characters() {
        let id = "bNbA3TEQVL60xlgCcqdz4ZPHFZ711cZ3hmkpGttDt_U";
        assert_eq!(ArweaveId::parse(id).unwrap().as_str(), id);
        assert!(ArweaveId::parse(&id[1..]).is_err());
        assert!(ArweaveId::parse(format!("{}=", &id[1..])).is_err());
        assert!(ArweaveId::parse(id.replace('_', "/")).is_err());
    }

    #[test]
    fn states_and_modes_round_trip() {
        for m in ArchiveMode::ALL {
            assert_eq!(ArchiveMode::parse(m.as_str()), Some(*m));
        }
        for s in ArchiveState::ALL {
            assert_eq!(ArchiveState::parse(s.as_str()), Some(*s));
        }
        assert_eq!(
            AnchorState::parse("skipped_no_credits"),
            Some(AnchorState::SkippedNoCredits)
        );
    }

    #[test]
    fn anchoring_intervals_are_bounded() {
        let tenant = TenantId::from_uuid(uuid::Uuid::nil());
        let off = AnchoringSettings::disabled(tenant);
        assert!(!off.enabled);
        assert_eq!(off.interval_minutes, 60);
        assert_eq!(AnchoringSettings::check_interval(15), Ok(15));
        assert!(AnchoringSettings::check_interval(14).is_err());
        assert!(AnchoringSettings::check_interval(7 * 24 * 60 + 1).is_err());
    }
}
