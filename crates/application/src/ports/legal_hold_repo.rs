//! Legal holds and what they are on (`legal_holds`, `legal_hold_targets`; retention R7 to R9).
//! Reached through [`crate::uow::Tx::legal_holds`]. Whether something is covered is asked through
//! [`crate::ports::RetentionRepo`].
//!
//! Holds are only added and lifted, targets only added: there is no delete, and the database
//! refuses one. Every method that changes a hold takes the tenant's deletion lock exclusively
//! ([`crate::ports::RetentionRepo::lock_exclusive`]), so call it before locking nodes.

use async_trait::async_trait;
use rustdrive_domain::{
    HeldTarget, HoldId, HoldTarget, LegalHold, NodeId, SubjectId, TenantId, Timestamp,
};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

/// A hold with how much it is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldSummary {
    pub hold: LegalHold,
    /// Targets a person added.
    pub targets: u64,
    /// Targets added by moves out of a held folder.
    pub derived: u64,
}

/// A move of `node`, with its subtree, to `new_parent`, about to happen.
#[derive(Debug, Clone, Copy)]
pub struct Departure<'a> {
    pub tenant: TenantId,
    pub node: NodeId,
    pub new_parent: NodeId,
    /// `None` for a system action.
    pub by: Option<&'a SubjectId>,
    pub at: Timestamp,
}

#[async_trait]
pub trait LegalHoldRepo: Send {
    /// Stores an active hold without targets (`hold.release` is ignored). `conflict` when the ID
    /// exists.
    async fn insert(&mut self, hold: &LegalHold) -> Result<(), AppError>;

    async fn get(&mut self, tenant: TenantId, id: HoldId) -> Result<Option<HoldSummary>, AppError>;

    /// The tenant's holds, newest first; only the active ones with `active_only`.
    async fn list(
        &mut self,
        tenant: TenantId,
        active_only: bool,
        page: &PageRequest,
    ) -> Result<Page<HoldSummary>, AppError>;

    /// Adds `targets` to an active hold and returns those it was not on yet. `conflict` when the
    /// hold is lifted, `not_found` when it does not exist. The caller checks that the nodes are
    /// the tenant's and the number of targets ([`rustdrive_domain::MAX_HOLD_TARGETS`]).
    async fn add_targets(
        &mut self,
        tenant: TenantId,
        id: HoldId,
        targets: &[HoldTarget],
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<Vec<HoldTarget>, AppError>;

    /// What the hold is on, oldest first.
    async fn targets(
        &mut self,
        tenant: TenantId,
        id: HoldId,
        page: &PageRequest,
    ) -> Result<Page<HeldTarget>, AppError>;

    /// Lifts an active hold at the database's time and returns it; `None` when there is no
    /// active hold with this ID.
    async fn release(
        &mut self,
        tenant: TenantId,
        id: HoldId,
        by: &SubjectId,
        reason: &str,
    ) -> Result<Option<LegalHold>, AppError>;

    /// Keeps the holds on a node that leaves a held folder (R7): every hold that covers it
    /// through a folder above it, and neither names the node nor covers `new_parent`, gets the
    /// node as a derived target. Call it in the move's transaction, before the node changes
    /// parent. Holds lifted less than 7 days ago follow too. Returns the holds that gained the
    /// node.
    async fn follow_move(&mut self, departure: Departure<'_>) -> Result<Vec<HoldId>, AppError>;

    /// The nodes among `nodes` that a permanent delete in parts has already taken something from
    /// (R5): one is being deleted itself, or is a folder below or above a node that is.
    async fn partly_deleted(
        &mut self,
        tenant: TenantId,
        nodes: &[NodeId],
    ) -> Result<Vec<NodeId>, AppError>;
}
