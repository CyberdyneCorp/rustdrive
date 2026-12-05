use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{Group, GroupId, GroupMember, GroupSummary, SubjectId, TenantId};

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::GroupRepo;
use crate::ports::page::{Page, PageRequest};

#[derive(Debug, Clone, Default)]
pub struct GroupTable {
    pub groups: BTreeMap<(TenantId, GroupId), Group>,
    pub members: BTreeMap<(TenantId, GroupId, SubjectId), GroupMember>,
}

impl GroupTable {
    fn members_of(&self, tenant: TenantId, group: GroupId) -> impl Iterator<Item = &GroupMember> {
        self.members
            .values()
            .filter(move |m| m.tenant == tenant && m.group == group)
    }
}

#[async_trait]
impl GroupRepo for FakeTx {
    async fn insert(&mut self, group: &Group) -> Result<(), AppError> {
        let table = &mut self.state().groups;
        let taken = table.groups.values().any(|g| {
            g.tenant == group.tenant && g.name.to_lowercase() == group.name.to_lowercase()
        });
        if taken {
            return Err(AppError::conflict("a group of this name exists"));
        }
        table.groups.insert((group.tenant, group.id), group.clone());
        Ok(())
    }

    async fn get(&mut self, tenant: TenantId, id: GroupId) -> Result<Option<Group>, AppError> {
        Ok(self.state().groups.groups.get(&(tenant, id)).cloned())
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: GroupId,
    ) -> Result<Option<Group>, AppError> {
        // The fake transaction holds the whole state, so every read is already locked.
        GroupRepo::get(self, tenant, id).await
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<GroupSummary>, AppError> {
        let table = &self.state().groups;
        let mut groups: Vec<GroupSummary> = table
            .groups
            .values()
            .filter(|g| g.tenant == tenant)
            .map(|g| GroupSummary {
                group: g.clone(),
                members: u32::try_from(table.members_of(tenant, g.id).count()).unwrap_or(u32::MAX),
            })
            .collect();
        groups.sort_by_key(|s| (s.group.name.to_lowercase(), s.group.id));
        Ok(paginate(groups, page))
    }

    async fn delete(&mut self, tenant: TenantId, id: GroupId) -> Result<bool, AppError> {
        let table = &mut self.state().groups;
        table
            .members
            .retain(|(t, g, _), _| !(*t == tenant && *g == id));
        Ok(table.groups.remove(&(tenant, id)).is_some())
    }

    async fn member(
        &mut self,
        tenant: TenantId,
        group: GroupId,
        subject: &SubjectId,
    ) -> Result<Option<GroupMember>, AppError> {
        let key = (tenant, group, subject.clone());
        Ok(self.state().groups.members.get(&key).cloned())
    }

    async fn members(
        &mut self,
        tenant: TenantId,
        group: GroupId,
        page: &PageRequest,
    ) -> Result<Page<GroupMember>, AppError> {
        let all = self.all_members(tenant, group).await?;
        Ok(paginate(all, page))
    }

    async fn all_members(
        &mut self,
        tenant: TenantId,
        group: GroupId,
    ) -> Result<Vec<GroupMember>, AppError> {
        Ok(self
            .state()
            .groups
            .members_of(tenant, group)
            .cloned()
            .collect())
    }

    async fn insert_member(&mut self, member: &GroupMember) -> Result<(), AppError> {
        let key = (member.tenant, member.group, member.subject.clone());
        let table = &mut self.state().groups;
        if table.members.contains_key(&key) {
            return Err(AppError::conflict("already a member"));
        }
        table.members.insert(key, member.clone());
        Ok(())
    }

    async fn remove_member(
        &mut self,
        tenant: TenantId,
        group: GroupId,
        subject: &SubjectId,
    ) -> Result<bool, AppError> {
        let key = (tenant, group, subject.clone());
        Ok(self.state().groups.members.remove(&key).is_some())
    }

    async fn groups_of(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
    ) -> Result<Vec<GroupId>, AppError> {
        Ok(self
            .state()
            .groups
            .members
            .values()
            .filter(|m| m.tenant == tenant && m.subject == *subject)
            .map(|m| m.group)
            .collect())
    }
}
