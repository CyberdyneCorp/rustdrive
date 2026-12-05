//! The phase-3 ports whose adapter has not landed yet (decision C2).
//!
//! Phase 3 adds five transactional repositories (`metadata`, `metadata_schemas`, `labels`,
//! `annotations`, `comments`) and two service ports (`SearchIndex`, `SchemaValidator`), each
//! implemented by a later work stream (streams.md section 2). Until a stream overrides its
//! `Tx` accessor on `PgTx` (or wires its service), the accessor's default returns
//! [`NotWired`], whose methods fail with 501 `not_implemented`. The fakes implement them all.
//!
//! Two exceptions keep working paths intact:
//!
//! - `copy_node` succeeds without doing anything. Copying a node calls it for metadata and
//!   labels (decision C5), and without an adapter no document or label can have been stored, so
//!   there is nothing to copy.
//! - `MetadataSchemaRepo::latest` answers `None`. Every metadata write asks it for the schema
//!   to validate against, and without an adapter no schema can have been registered.
//!
//! Phase-3 task 8.6 removes this file and the accessor defaults.

use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{
    Annotation, AnnotationId, Comment, CommentId, FilterAst, Label, LabelId, LabelName,
    MetadataDoc, MetadataEntry, MetadataSchema, Namespace, Node, NodeId, SubjectId, TenantId,
    Timestamp,
};
use serde_json::Value;

use crate::error::{AppError, SchemaViolation};
use crate::ports::page::{Page, PageRequest};
use crate::ports::{
    AnnotationFilter, AnnotationRepo, CommentRepo, DetachedNode, LabelRepo, MetadataRepo,
    MetadataSchemaRepo, SchemaValidator, SearchCursor, SearchIndex, SearchOrder, SearchScope,
    Thread,
};

/// A port without an adapter in this build.
#[derive(Debug, Clone, Copy, Default)]
pub struct NotWired;

impl NotWired {
    /// A `&mut` to the zero-sized `NotWired`; leaking a zero-sized box allocates nothing.
    pub(crate) fn get() -> &'static mut NotWired {
        Box::leak(Box::new(NotWired))
    }
}

fn fail<T>() -> Result<T, AppError> {
    Err(AppError::not_implemented(
        "this repository has no adapter in this build",
    ))
}

#[async_trait]
impl MetadataRepo for NotWired {
    async fn get(
        &mut self,
        _: TenantId,
        _: NodeId,
        _: &Namespace,
    ) -> Result<Option<MetadataEntry>, AppError> {
        fail()
    }
    async fn get_for_update(
        &mut self,
        _: TenantId,
        _: NodeId,
        _: &Namespace,
    ) -> Result<Option<MetadataEntry>, AppError> {
        fail()
    }
    async fn list(&mut self, _: TenantId, _: NodeId) -> Result<Vec<MetadataEntry>, AppError> {
        fail()
    }
    async fn put(&mut self, _: &MetadataEntry) -> Result<(), AppError> {
        fail()
    }
    async fn delete(&mut self, _: TenantId, _: NodeId, _: &Namespace) -> Result<bool, AppError> {
        fail()
    }
    async fn copy_node(
        &mut self,
        _: TenantId,
        _: NodeId,
        _: NodeId,
        _: &SubjectId,
        _: Timestamp,
    ) -> Result<(), AppError> {
        Ok(())
    }
}

#[async_trait]
impl MetadataSchemaRepo for NotWired {
    async fn register(
        &mut self,
        _: TenantId,
        _: &Namespace,
        _: &Value,
        _: &SubjectId,
        _: Timestamp,
    ) -> Result<MetadataSchema, AppError> {
        fail()
    }
    async fn latest(
        &mut self,
        _: TenantId,
        _: &Namespace,
    ) -> Result<Option<MetadataSchema>, AppError> {
        Ok(None)
    }
    async fn get(
        &mut self,
        _: TenantId,
        _: &Namespace,
        _: u32,
    ) -> Result<Option<MetadataSchema>, AppError> {
        fail()
    }
    async fn list_latest(
        &mut self,
        _: TenantId,
        _: &PageRequest,
    ) -> Result<Page<MetadataSchema>, AppError> {
        fail()
    }
}

#[async_trait]
impl LabelRepo for NotWired {
    async fn create(&mut self, _: &Label) -> Result<(), AppError> {
        fail()
    }
    async fn get(&mut self, _: TenantId, _: LabelId) -> Result<Option<Label>, AppError> {
        fail()
    }
    async fn find_by_name(
        &mut self,
        _: TenantId,
        _: &LabelName,
    ) -> Result<Option<Label>, AppError> {
        fail()
    }
    async fn list(&mut self, _: TenantId, _: &PageRequest) -> Result<Page<Label>, AppError> {
        fail()
    }
    async fn update(&mut self, _: &Label) -> Result<bool, AppError> {
        fail()
    }
    async fn get_for_update(&mut self, _: TenantId, _: LabelId) -> Result<Option<Label>, AppError> {
        fail()
    }
    async fn delete(
        &mut self,
        _: TenantId,
        _: LabelId,
    ) -> Result<Option<Vec<DetachedNode>>, AppError> {
        fail()
    }
    async fn attach(
        &mut self,
        _: TenantId,
        _: NodeId,
        _: LabelId,
        _: &SubjectId,
        _: Timestamp,
    ) -> Result<bool, AppError> {
        fail()
    }
    async fn detach(&mut self, _: TenantId, _: NodeId, _: LabelId) -> Result<bool, AppError> {
        fail()
    }
    async fn labels_of(
        &mut self,
        _: TenantId,
        _: &[NodeId],
    ) -> Result<BTreeMap<NodeId, Vec<Label>>, AppError> {
        fail()
    }
    async fn copy_node(
        &mut self,
        _: TenantId,
        _: NodeId,
        _: NodeId,
        _: &SubjectId,
        _: Timestamp,
    ) -> Result<(), AppError> {
        Ok(())
    }
}

#[async_trait]
impl AnnotationRepo for NotWired {
    async fn insert(&mut self, _: &Annotation) -> Result<(), AppError> {
        fail()
    }
    async fn get(
        &mut self,
        _: TenantId,
        _: NodeId,
        _: AnnotationId,
    ) -> Result<Option<Annotation>, AppError> {
        fail()
    }
    async fn list(
        &mut self,
        _: TenantId,
        _: NodeId,
        _: AnnotationFilter,
        _: &PageRequest,
    ) -> Result<Page<Annotation>, AppError> {
        fail()
    }
    async fn update(&mut self, _: &Annotation) -> Result<bool, AppError> {
        fail()
    }
    async fn delete(&mut self, _: TenantId, _: NodeId, _: AnnotationId) -> Result<bool, AppError> {
        fail()
    }
}

#[async_trait]
impl CommentRepo for NotWired {
    async fn insert(&mut self, _: &Comment) -> Result<(), AppError> {
        fail()
    }
    async fn get(
        &mut self,
        _: TenantId,
        _: NodeId,
        _: CommentId,
    ) -> Result<Option<Comment>, AppError> {
        fail()
    }
    async fn get_for_update(
        &mut self,
        _: TenantId,
        _: NodeId,
        _: CommentId,
    ) -> Result<Option<Comment>, AppError> {
        fail()
    }
    async fn list_threads(
        &mut self,
        _: TenantId,
        _: NodeId,
        _: Option<bool>,
        _: &PageRequest,
    ) -> Result<Page<Thread>, AppError> {
        fail()
    }
    async fn update(&mut self, _: &Comment) -> Result<bool, AppError> {
        fail()
    }
    async fn delete(&mut self, _: TenantId, _: NodeId, _: CommentId) -> Result<bool, AppError> {
        fail()
    }
    async fn reply_count(&mut self, _: TenantId, _: NodeId, _: CommentId) -> Result<u32, AppError> {
        fail()
    }
}

#[async_trait]
impl SearchIndex for NotWired {
    async fn candidates(
        &self,
        _: &SearchScope,
        _: &FilterAst,
        _: SearchOrder,
        _: Option<&SearchCursor>,
        _: usize,
    ) -> Result<Vec<Node>, AppError> {
        fail()
    }
}

impl SchemaValidator for NotWired {
    fn check_schema(&self, _: &Value) -> Result<(), AppError> {
        fail()
    }
    fn validate(
        &self,
        _: &MetadataSchema,
        _: &MetadataDoc,
    ) -> Result<Vec<SchemaViolation>, AppError> {
        fail()
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::error::ErrorCode;

    #[tokio::test]
    async fn every_call_is_not_implemented_but_copies_and_schema_lookups_find_nothing() {
        let t = TenantId::from_uuid(Uuid::from_u128(1));
        let n = NodeId::from_uuid(Uuid::from_u128(2));
        let ns = Namespace::parse("legal.contract").unwrap();
        let who = SubjectId::new("alice");
        let at = time::OffsetDateTime::UNIX_EPOCH;
        let repo = NotWired::get();
        let err = MetadataRepo::get(repo, t, n, &ns).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotImplemented);
        let err = repo.labels_of(t, &[n]).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotImplemented);
        let err = repo.reply_count(t, n, CommentId::from_uuid(Uuid::from_u128(3)));
        assert_eq!(err.await.unwrap_err().code(), ErrorCode::NotImplemented);
        assert!(
            MetadataRepo::copy_node(repo, t, n, n, &who, at)
                .await
                .is_ok()
        );
        assert!(LabelRepo::copy_node(repo, t, n, n, &who, at).await.is_ok());
        let schema = MetadataSchemaRepo::latest(repo, t, &ns).await.unwrap();
        assert_eq!(schema, None, "no schema can have been registered");
        let err = NotWired.check_schema(&Value::Bool(true)).unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotImplemented);
    }
}
