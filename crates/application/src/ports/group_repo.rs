//! Groups and their members (decision B5). Reached through [`crate::uow::Tx::groups`].
//!
//! The rows are the source of the group admin API and of the `group#member` relationships
//! Rustdrive writes to the `ReBAC` graph; [`GroupRepo::get`] is also the tenant-scoped lookup
//! that resolves a group named in a grant (`ScopedSubject::resolve`).

use async_trait::async_trait;
use rustdrive_domain::{Group, GroupId, GroupMember, GroupSummary, SubjectId, TenantId};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

#[async_trait]
pub trait GroupRepo: Send {
    /// Adds a group. A name another group of the tenant has (case-insensitively) is
    /// `conflict`.
    async fn insert(&mut self, group: &Group) -> Result<(), AppError>;

    async fn get(&mut self, tenant: TenantId, id: GroupId) -> Result<Option<Group>, AppError>;

    /// Like [`Self::get`], and locks the group until the transaction ends, so membership
    /// changes and the deletion of one group are serialized.
    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: GroupId,
    ) -> Result<Option<Group>, AppError>;

    /// The tenant's groups by name, with their member counts.
    async fn list(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<GroupSummary>, AppError>;

    /// Deletes a group and its member rows; returns whether it existed.
    async fn delete(&mut self, tenant: TenantId, id: GroupId) -> Result<bool, AppError>;

    async fn member(
        &mut self,
        tenant: TenantId,
        group: GroupId,
        subject: &SubjectId,
    ) -> Result<Option<GroupMember>, AppError>;

    /// A group's members in order of subject.
    async fn members(
        &mut self,
        tenant: TenantId,
        group: GroupId,
        page: &PageRequest,
    ) -> Result<Page<GroupMember>, AppError>;

    /// Every member of a group (a deletion removes them all).
    async fn all_members(
        &mut self,
        tenant: TenantId,
        group: GroupId,
    ) -> Result<Vec<GroupMember>, AppError>;

    /// Adds a member; a second insert of the same subject is `conflict`.
    async fn insert_member(&mut self, member: &GroupMember) -> Result<(), AppError>;

    /// Removes a member; returns whether they were one.
    async fn remove_member(
        &mut self,
        tenant: TenantId,
        group: GroupId,
        subject: &SubjectId,
    ) -> Result<bool, AppError>;

    /// The groups `subject` belongs to (shared-with-me reads their shares too).
    async fn groups_of(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
    ) -> Result<Vec<GroupId>, AppError>;
}
