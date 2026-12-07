//! Audit checkpoint anchoring (phase 6, decisions C13 and C14): the tenant setting behind
//! `drive.admin.audit`, the `audit.anchor_scan` singleton and the `audit.anchor` job. W2-ANCHOR
//! implements this module; verification is in [`crate::audit::anchors`].

/// The job kind that anchors one checkpoint.
pub const ANCHOR_KIND: &str = "audit.anchor";
/// The singleton that finds the checkpoints to anchor, once per tenant interval.
pub const SCAN_NAME: &str = "audit.anchor_scan";
