//! The phase-3 operations (metadata, schemas, labels, annotations, comments and search) called
//! with tenant A's IDs: A's file is not found and the catalogs leak nothing of A.
//!
//! Routes still contract-first stubs until their wave-2 and wave-3 streams land are wrapped in
//! [`stub`], which also accepts 501 `not_implemented`. A stream that implements an operation
//! removes its `stub` wrapper here, so the sweep then holds it to the expectation (the labels
//! have landed).

use rustdrive_client::types::PageQuery;
use rustdrive_client::types::annotations::{
    CreateAnnotationRequest, ListAnnotationsQuery, UpdateAnnotationRequest,
};
use rustdrive_client::types::comments::{
    CreateCommentRequest, ListCommentsQuery, UpdateCommentRequest,
};
use rustdrive_client::types::files::ListFilesQuery;
use rustdrive_client::types::labels::{CreateLabelRequest, LabelList, UpdateLabelRequest};
use rustdrive_client::types::metadata::RegisterMetadataSchemaRequest;
use rustdrive_client::{Error, Result};
use serde_json::json;
use uuid::Uuid;

use super::{Attacker, Case, Expect, admin, case, no_leak, not_found};
use crate::tenant_a::TenantA;

const NAMESPACE: &str = "legal.contract";

/// Whether a catalog listing shows `label`, as a case outcome: a success when it does, a bare
/// 404 when it does not, and the listing's own error (401 unauthenticated) when it failed.
fn listing_of(listed: &Result<LabelList>, label: Uuid) -> Result<String> {
    match listed {
        Ok(list) if list.labels.iter().any(|l| l.id == label) => Ok(format!("{list:?}")),
        Ok(_) => Err(Error::UnexpectedStatus {
            status: 404,
            body: String::new(),
        }),
        Err(e) => Err(Error::UnexpectedStatus {
            status: e.status().unwrap_or_default(),
            body: String::new(),
        }),
    }
}

/// A case whose route may still be a 501 stub.
fn stub(mut case: Case) -> Case {
    case.stub = true;
    case
}

impl Attacker {
    pub(super) async fn phase_three(&self, a: &TenantA) -> Vec<Case> {
        let mut cases = self.metadata(a).await;
        cases.extend(self.schemas().await);
        cases.extend(self.labels(a).await);
        cases.extend(self.annotations(a).await);
        cases.extend(self.comments(a).await);
        cases
    }

    async fn metadata(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let doc = json!({"status": "signed"});
        let search = ListFilesQuery {
            q: Some("name ~ \"a\"".into()),
            ..ListFilesQuery::default()
        };
        vec![
            not_found(
                "getMetadata",
                "A's file",
                c.get_metadata(a.file, NAMESPACE).await,
            ),
            not_found(
                "putMetadata",
                "A's file",
                c.put_metadata(a.file, NAMESPACE, &doc, None).await,
            ),
            not_found(
                "patchMetadata",
                "A's file",
                c.patch_metadata(a.file, NAMESPACE, &doc, None).await,
            ),
            not_found(
                "deleteMetadata",
                "A's file",
                c.delete_metadata(a.file, NAMESPACE, None).await,
            ),
            stub(no_leak("listFiles", c.search_files(&search).await)),
        ]
    }

    /// The schema catalog is tenant-wide (decision C13): a caller from another tenant sees
    /// nothing of A's, and its own registration lands in its own tenant. A member of A reads
    /// A's schemas by design, so for that caller only the success is asserted.
    async fn schemas(&self) -> Vec<Case> {
        let c = &self.c;
        let schema = RegisterMetadataSchemaRequest {
            namespace: "probe.schema".into(),
            schema: json!({"type": "object"}),
        };
        let list = c.list_metadata_schemas(&PageQuery::default()).await;
        let get = c.get_metadata_schema(NAMESPACE, None).await;
        let reads = if self.cross_tenant {
            vec![
                no_leak("listMetadataSchemas", list),
                not_found("getMetadataSchema", "A's namespace", get),
            ]
        } else {
            vec![
                case(
                    "listMetadataSchemas",
                    "A's catalog",
                    Expect::NoLeak,
                    list.map(drop),
                ),
                case(
                    "getMetadataSchema",
                    "A's catalog",
                    Expect::NoLeak,
                    get.map(drop),
                ),
            ]
        };
        let mut cases = vec![admin(no_leak(
            "registerMetadataSchema",
            c.register_metadata_schema(&schema).await,
        ))];
        cases.extend(reads);
        cases
    }

    /// The catalog is tenant-wide: a member of A lists A's label and may attach it to their own
    /// file, so those two cases apply to another tenant only. Changing the catalog needs the
    /// admin scope, which A's member lacks.
    async fn labels(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let label = CreateLabelRequest {
            name: "probe".into(),
            color: "#000000".into(),
        };
        let recolor = UpdateLabelRequest {
            color: Some("#ffffff".into()),
            ..UpdateLabelRequest::default()
        };
        let listed = c.list_labels(&PageQuery::default()).await;
        let lists_a = listing_of(&listed, a.label);
        let own = c.create_label(&label).await;
        let own_label = own.as_ref().map_or_else(|_| Uuid::now_v7(), |l| l.id);
        let mut cases = vec![
            no_leak("listLabels", listed),
            no_leak("createLabel", own),
            admin(not_found(
                "updateLabel",
                "A's label",
                c.update_label(a.label, &recolor).await,
            )),
            admin(not_found(
                "deleteLabel",
                "A's label",
                c.delete_label(a.label).await,
            )),
            not_found(
                "attachLabel",
                "A's file",
                c.attach_label(a.file, own_label).await,
            ),
            not_found(
                "detachLabel",
                "A's file",
                c.detach_label(a.file, a.label).await,
            ),
        ];
        if self.cross_tenant {
            cases.extend([
                not_found("listLabels", "A's label", lists_a),
                not_found(
                    "attachLabel",
                    "A's label",
                    c.attach_label(self.file, a.label).await,
                ),
                not_found(
                    "detachLabel",
                    "A's label",
                    c.detach_label(self.file, a.label).await,
                ),
            ]);
        }
        cases
    }

    async fn annotations(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let id = Uuid::now_v7();
        let create = CreateAnnotationRequest {
            anchor: json!({"type": "text_range", "start": 0, "end": 1}),
            body: json!({"text": "probe"}),
        };
        let resolve = UpdateAnnotationRequest {
            resolved: Some(true),
            ..UpdateAnnotationRequest::default()
        };
        vec![
            stub(not_found(
                "listAnnotations",
                "A's file",
                c.list_annotations(a.file, &ListAnnotationsQuery::default())
                    .await,
            )),
            stub(not_found(
                "createAnnotation",
                "A's file",
                c.create_annotation(a.file, &create).await,
            )),
            stub(not_found(
                "getAnnotation",
                "A's file",
                c.get_annotation(a.file, id).await,
            )),
            stub(not_found(
                "updateAnnotation",
                "A's file",
                c.update_annotation(a.file, id, &resolve).await,
            )),
            stub(not_found(
                "deleteAnnotation",
                "A's file",
                c.delete_annotation(a.file, id).await,
            )),
        ]
    }

    async fn comments(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let id = Uuid::now_v7();
        let create = CreateCommentRequest {
            body: "probe".into(),
            anchor: None,
            parent_id: None,
        };
        let resolve = UpdateCommentRequest {
            resolved: Some(true),
            ..UpdateCommentRequest::default()
        };
        vec![
            stub(not_found(
                "listComments",
                "A's file",
                c.list_comments(a.file, &ListCommentsQuery::default()).await,
            )),
            stub(not_found(
                "createComment",
                "A's file",
                c.create_comment(a.file, &create).await,
            )),
            stub(not_found(
                "getComment",
                "A's file",
                c.get_comment(a.file, id).await,
            )),
            stub(not_found(
                "updateComment",
                "A's file",
                c.update_comment(a.file, id, &resolve).await,
            )),
            stub(not_found(
                "deleteComment",
                "A's file",
                c.delete_comment(a.file, id).await,
            )),
        ]
    }
}
