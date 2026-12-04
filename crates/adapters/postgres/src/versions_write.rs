//! `VersionWriter` (stub; owned by W3-UPLOAD).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::VersionWriter;
use rustdrive_domain::{NodeId, TenantId, Version, VersionId};

use crate::error::pending;
use crate::tx::PgTx;

#[async_trait]
impl VersionWriter for PgTx {
    async fn next_number(&mut self, _tenant: TenantId, _node: NodeId) -> Result<u32, AppError> {
        Err(pending("VersionWriter::next_number"))
    }

    async fn insert(&mut self, _version: &Version) -> Result<(), AppError> {
        Err(pending("VersionWriter::insert"))
    }

    async fn update(&mut self, _version: &Version) -> Result<(), AppError> {
        Err(pending("VersionWriter::update"))
    }

    async fn delete(&mut self, _tenant: TenantId, _id: VersionId) -> Result<(), AppError> {
        Err(pending("VersionWriter::delete"))
    }
}
