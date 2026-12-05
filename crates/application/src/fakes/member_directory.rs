use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{Subject, SubjectId, SubjectRecord, TenantId, Timestamp};

use super::FakeTx;
use crate::error::AppError;
use crate::ports::MemberDirectory;

/// Who signed in to which tenant, and when first.
#[derive(Debug, Clone, Default)]
pub struct MemberTable {
    pub users: BTreeMap<(TenantId, SubjectId), Timestamp>,
}

#[async_trait]
impl MemberDirectory for FakeTx {
    async fn record(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError> {
        let users = &mut self.state().members.users;
        users.entry((tenant, subject.clone())).or_insert(at);
        Ok(())
    }

    async fn find(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
    ) -> Result<Option<SubjectRecord>, AppError> {
        let key = (tenant, subject.clone());
        let known = self.state().members.users.contains_key(&key);
        Ok(known.then(|| SubjectRecord {
            tenant,
            subject: Subject::User(subject.clone()),
        }))
    }
}
