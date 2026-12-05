//! The users of a tenant: every subject that has signed in to it. Reached through
//! [`crate::uow::Tx::members`].
//!
//! Users are identity-provider subjects, global across organizations, so a subject named in a
//! request says nothing about the tenant it belongs to. This directory is the tenant-scoped
//! lookup that resolves a user named in a grant, a group membership or an ownership transfer
//! (`ScopedSubject::resolve`, design D-2.1): a subject that never signed in to the tenant, and
//! so every user of another tenant only, answers 422 `invalid_subject`. The tenant resolver
//! records each caller on their first request ([`crate::usecases::tenancy::Provisioner`]).

use async_trait::async_trait;
use rustdrive_domain::{SubjectId, SubjectRecord, TenantId, Timestamp};

use crate::error::AppError;

#[async_trait]
pub trait MemberDirectory: Send {
    /// Records that `subject` signed in to `tenant`; recording them again changes nothing.
    async fn record(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError>;

    /// The user, if they ever signed in to `tenant`.
    async fn find(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
    ) -> Result<Option<SubjectRecord>, AppError>;
}
