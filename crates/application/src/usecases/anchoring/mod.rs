//! Audit checkpoint anchoring (phase 6, decisions C13 and C14): the tenant setting behind
//! `drive.admin.audit`, the `audit.anchor_scan` singleton and the `audit.anchor` job. W2-ANCHOR
//! implements this module; verification is in [`crate::audit::anchors`].
