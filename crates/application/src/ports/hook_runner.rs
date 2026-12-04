//! The pre-commit extension point of the upload pipeline. Phase 1 accepts every upload;
//! WebAssembly hooks attach here in phase 5.

use std::fmt;

use async_trait::async_trait;
use rustdrive_domain::{NodeId, TenantId, VersionId};

use crate::error::AppError;

/// What a pre-commit hook sees about the version about to become visible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreCommit {
    pub tenant: TenantId,
    pub node: NodeId,
    pub version: VersionId,
    pub name: String,
    pub mime_type: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Accept,
    /// The reason is shown to the uploader.
    Reject(String),
}

#[async_trait]
pub trait HookRunner: Send + Sync + fmt::Debug {
    async fn pre_commit(&self, upload: &PreCommit) -> Result<Verdict, AppError>;
}

/// The phase-1 adapter: accepts every upload without delay.
#[derive(Debug, Clone, Copy, Default)]
pub struct AcceptAll;

#[async_trait]
impl HookRunner for AcceptAll {
    async fn pre_commit(&self, _upload: &PreCommit) -> Result<Verdict, AppError> {
        Ok(Verdict::Accept)
    }
}
