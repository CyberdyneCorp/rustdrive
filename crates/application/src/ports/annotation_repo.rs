//! Annotations (`annotations`, design D-3.5). Reached through [`crate::uow::Tx::annotations`].
//!
//! Every method is scoped to one tenant and file: an annotation ID of another file answers
//! like an unknown one.

use async_trait::async_trait;
use rustdrive_domain::{Annotation, AnnotationId, NodeId, TenantId, VersionId};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

/// Which annotations of a file to list; `None` filters nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AnnotationFilter {
    /// Only those made on this version.
    pub version: Option<VersionId>,
    /// Only resolved (`true`) or open (`false`) ones.
    pub resolved: Option<bool>,
}

#[async_trait]
pub trait AnnotationRepo: Send {
    async fn insert(&mut self, annotation: &Annotation) -> Result<(), AppError>;

    async fn get(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        id: AnnotationId,
    ) -> Result<Option<Annotation>, AppError>;

    /// The file's annotations, oldest first (then by ID).
    async fn list(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        filter: AnnotationFilter,
        page: &PageRequest,
    ) -> Result<Page<Annotation>, AppError>;

    /// Stores the body, `edited_at` and resolution of `annotation`; returns whether it existed.
    async fn update(&mut self, annotation: &Annotation) -> Result<bool, AppError>;

    /// Returns whether it existed.
    async fn delete(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        id: AnnotationId,
    ) -> Result<bool, AppError>;
}
