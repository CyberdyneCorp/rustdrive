//! Tenant credits for Arweave uploads (`GET /v1/admin/credits`, phase 6, decision C12):
//! `rustdrive:admin` and the admin role. Operators grant credits with
//! `rustdrive admin credits grant`; there is no REST route that adds any. Amounts are winston
//! as decimal strings.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

/// One ledger movement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LedgerKind {
    /// An operator added credits.
    Grant,
    /// An upload's estimate was taken from the balance.
    Reserve,
    /// The upload was confirmed: the reservation is spent.
    Settle,
    /// The upload failed: the reservation went back to the balance.
    Refund,
}

/// What a reservation pays for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CreditRefKind {
    ArweaveArchive,
    AuditAnchor,
    SiteSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LedgerEntry {
    pub kind: LedgerKind,
    /// Winston.
    pub amount: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_kind: Option<CreditRefKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// The balance and one page of the ledger, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Credits {
    /// Winston available for new uploads.
    #[schema(example = "250000000000")]
    pub balance: String,
    pub ledger: Vec<LedgerEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}
