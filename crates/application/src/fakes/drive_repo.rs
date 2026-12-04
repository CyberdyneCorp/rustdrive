use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{Drive, DriveId, DriveMember, SubjectId, TenantId};

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::DriveRepo;
use crate::ports::page::{Page, PageRequest};

#[derive(Debug, Clone, Default)]
pub struct DriveTable {
    pub drives: BTreeMap<DriveId, Drive>,
    pub members: BTreeMap<(DriveId, SubjectId), DriveMember>,
}

impl DriveTable {
    pub(crate) fn find(&self, tenant: TenantId, id: DriveId) -> Option<&Drive> {
        self.drives.get(&id).filter(|d| d.tenant == tenant)
    }
}

#[async_trait]
impl DriveRepo for FakeTx {
    async fn get(&mut self, tenant: TenantId, id: DriveId) -> Result<Option<Drive>, AppError> {
        Ok(self.state().drives.find(tenant, id).cloned())
    }

    async fn get_many(
        &mut self,
        tenant: TenantId,
        ids: &[DriveId],
    ) -> Result<Vec<Drive>, AppError> {
        let table = &self.state().drives;
        Ok(ids
            .iter()
            .filter_map(|id| table.find(tenant, *id).cloned())
            .collect())
    }

    async fn personal(
        &mut self,
        tenant: TenantId,
        owner: &SubjectId,
    ) -> Result<Option<Drive>, AppError> {
        let drives = &self.state().drives.drives;
        Ok(drives
            .values()
            .find(|d| d.tenant == tenant && d.is_personal_of(owner))
            .cloned())
    }

    async fn insert_if_absent(&mut self, drive: &Drive) -> Result<bool, AppError> {
        if let rustdrive_domain::DriveKind::Personal { owner } = &drive.kind
            && self.personal(drive.tenant, owner).await?.is_some()
        {
            return Ok(false);
        }
        self.state().drives.drives.insert(drive.id, drive.clone());
        Ok(true)
    }

    async fn rename(&mut self, tenant: TenantId, id: DriveId, name: &str) -> Result<(), AppError> {
        let drive = self
            .state()
            .drives
            .drives
            .get_mut(&id)
            .filter(|d| d.tenant == tenant)
            .ok_or_else(AppError::not_found)?;
        name.clone_into(&mut drive.name);
        Ok(())
    }

    async fn members(
        &mut self,
        tenant: TenantId,
        drive: DriveId,
        page: &PageRequest,
    ) -> Result<Page<DriveMember>, AppError> {
        let members: Vec<_> = self
            .state()
            .drives
            .members
            .values()
            .filter(|m| m.tenant == tenant && m.drive == drive)
            .cloned()
            .collect();
        Ok(paginate(members, page))
    }

    async fn member(
        &mut self,
        tenant: TenantId,
        drive: DriveId,
        subject: &SubjectId,
    ) -> Result<Option<DriveMember>, AppError> {
        let members = &self.state().drives.members;
        Ok(members
            .get(&(drive, subject.clone()))
            .filter(|m| m.tenant == tenant)
            .cloned())
    }

    async fn put_member(&mut self, member: &DriveMember) -> Result<(), AppError> {
        if self
            .state()
            .drives
            .find(member.tenant, member.drive)
            .is_none()
        {
            return Err(AppError::not_found());
        }
        let key = (member.drive, member.subject.clone());
        self.state().drives.members.insert(key, member.clone());
        Ok(())
    }

    async fn remove_member(
        &mut self,
        tenant: TenantId,
        drive: DriveId,
        subject: &SubjectId,
    ) -> Result<bool, AppError> {
        let members = &mut self.state().drives.members;
        let key = (drive, subject.clone());
        if members.get(&key).is_some_and(|m| m.tenant == tenant) {
            members.remove(&key);
            return Ok(true);
        }
        Ok(false)
    }
}
