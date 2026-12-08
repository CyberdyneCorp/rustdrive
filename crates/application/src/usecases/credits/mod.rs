//! Tenant credits in winston (phase 6, decision C12): operator grants (`rustdrive admin credits
//! grant`, audited `credits.granted`) and the tenant admin's view (`GET /v1/admin/credits`).
//! W2-ARCHIVE implements this module; reservations, settlements and refunds go through
//! [`crate::ports::CreditsRepo`] inside the archive, anchor and site use cases.

pub mod grant;
pub mod view;

pub use grant::grant;
pub use view::{CreditsView, view};
