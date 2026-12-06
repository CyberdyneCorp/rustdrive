//! Tenant credits for Arweave uploads, in winston (phase 6, decision C12).
//!
//! Operators grant credits; a confirmed archive, anchor or Arweave site publish reserves its
//! estimate in the transaction that redeems the confirmation token; confirmation settles the
//! reservation and failure refunds it. The balance never goes below zero.

use uuid::Uuid;

use crate::Timestamp;
use crate::arweave::Winston;
use crate::ids::{SubjectId, TenantId};
use crate::ipfs::wire_enum;

wire_enum! {
    /// One ledger movement (`credit_ledger.kind`).
    LedgerKind {
        /// An operator added credits (`rustdrive admin credits grant`).
        Grant => "grant",
        /// An upload's estimate was taken from the balance.
        Reserve => "reserve",
        /// The upload was confirmed: the reservation is spent.
        Settle => "settle",
        /// The upload failed: the reservation went back to the balance.
        Refund => "refund",
    }
}

wire_enum! {
    /// What a reservation pays for (`credit_ledger.ref_kind`).
    CreditRefKind {
        Archive => "arweave_archive",
        Anchor => "audit_anchor",
        Site => "site_snapshot",
    }
}

/// The record a ledger movement belongs to: an archive, a checkpoint anchor or a site snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CreditRef {
    pub kind: CreditRefKind,
    /// The archive or snapshot ID; for an anchor, a UUID derived from tenant and sequence by
    /// the use case.
    pub id: Uuid,
}

/// One row of `credit_ledger`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerEntry {
    pub tenant: TenantId,
    pub kind: LedgerKind,
    pub amount: Winston,
    /// `None` for grants.
    pub reference: Option<CreditRef>,
    /// The operator or user behind the movement; `None` for jobs.
    pub actor: Option<SubjectId>,
    pub at: Timestamp,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_round_trip() {
        for k in LedgerKind::ALL {
            assert_eq!(LedgerKind::parse(k.as_str()), Some(*k));
        }
        for k in CreditRefKind::ALL {
            assert_eq!(CreditRefKind::parse(k.as_str()), Some(*k));
        }
        assert_eq!(LedgerKind::parse("debit"), None);
    }
}
