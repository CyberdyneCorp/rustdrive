use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{
    Drive, DriveId, DriveKind, DriveMember, DriveRole, DriveSlug, NewNode, Node, NodeKind,
    NodeName, SubjectId, TenantId,
};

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

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: DriveId,
    ) -> Result<Option<Drive>, AppError> {
        // Fake transactions are serializable already.
        self.get(tenant, id).await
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

    async fn by_slug(
        &mut self,
        tenant: TenantId,
        slug: &DriveSlug,
    ) -> Result<Option<Drive>, AppError> {
        let drives = &self.state().drives.drives;
        Ok(drives
            .values()
            .find(|d| d.tenant == tenant && &d.slug == slug)
            .cloned())
    }

    async fn slugs_like(
        &mut self,
        tenant: TenantId,
        base: &DriveSlug,
    ) -> Result<Vec<DriveSlug>, AppError> {
        let suffixed = format!("{}-", base.as_str());
        let numbered = |s: &str| {
            s.strip_prefix(suffixed.as_str())
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        };
        let drives = &self.state().drives.drives;
        Ok(drives
            .values()
            .filter(|d| d.tenant == tenant)
            .filter(|d| &d.slug == base || numbered(d.slug.as_str()))
            .map(|d| d.slug.clone())
            .collect())
    }

    async fn insert_if_absent(&mut self, drive: &Drive) -> Result<bool, AppError> {
        if let DriveKind::Personal { owner } = &drive.kind
            && self.personal(drive.tenant, owner).await?.is_some()
        {
            return Ok(false);
        }
        if self.by_slug(drive.tenant, &drive.slug).await?.is_some() {
            return Err(AppError::conflict("another drive has this slug"));
        }
        let root = root_of(drive)?;
        let state = self.state();
        state.drives.drives.insert(drive.id, drive.clone());
        state.tree.nodes.insert(root.id, root);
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

    async fn has_other_organizer(
        &mut self,
        tenant: TenantId,
        drive: DriveId,
        except: &SubjectId,
    ) -> Result<bool, AppError> {
        Ok(self.state().drives.members.values().any(|m| {
            m.tenant == tenant
                && m.drive == drive
                && m.role == DriveRole::Organizer
                && &m.subject != except
        }))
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

/// The root folder [`DriveRepo::insert_if_absent`] creates with a drive.
fn root_of(drive: &Drive) -> Result<Node, AppError> {
    let new = NewNode {
        id: drive.root,
        kind: NodeKind::Folder,
        name: NodeName::parse(drive.name.clone())?,
        created_by: drive.created_by.clone(),
        at: drive.created_at,
    };
    Ok(Node::root(drive.tenant, drive.id, new))
}
