//! Phase-3 task 8.1: metadata survives new versions. Through a real `rustdrive serve` node on
//! PostgreSQL and an S3 store, a file gets a schema-backed metadata document, a free-form one, a
//! label and an annotation on its first version; then two new versions are uploaded and the
//! first is restored. After every step the metadata documents (with their `ETag`s and schema
//! versions), the labels and the annotations read back exactly as they were, the annotation still pointing at the first
//! version. Only `onCurrentVersion` moves: a restore copies the old version into a new current
//! one, so the annotation stays on a version that is no longer current.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (and `psql`) and `RUSTDRIVE_CONFORMANCE_ENDPOINT` (an S3
//! store with the dev credentials); skipped when either is unset, unless
//! `RUSTDRIVE_REQUIRE_DATABASE` or `RUSTDRIVE_REQUIRE_CONFORMANCE` is set (CI sets both).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::net::TcpListener;
use std::time::Duration;

use rustdrive_client::types::PageQuery;
use rustdrive_client::types::annotations::{
    Annotation, CreateAnnotationRequest, ListAnnotationsQuery,
};
use rustdrive_client::types::drives::DriveKind;
use rustdrive_client::types::labels::CreateLabelRequest;
use rustdrive_client::types::metadata::{MetadataDocument, RegisterMetadataSchemaRequest};
use rustdrive_client::{Client, DownloadOptions, PartialFile, UploadTarget};
use serde_json::{Value, json};
use uuid::Uuid;

use support::issuer::TestIssuer;
use support::node::{Cluster, fresh_database};

const ORG: &str = "org-metadata-versions";
const CONTRACT: &str = "legal.contract";
const NOTES: &str = "team.notes";

fn backing_services() -> Option<(String, String)> {
    let (Ok(db), Ok(s3)) = (
        std::env::var("RUSTDRIVE_TEST_DATABASE_URL"),
        std::env::var("RUSTDRIVE_CONFORMANCE_ENDPOINT"),
    ) else {
        for name in [
            "RUSTDRIVE_REQUIRE_DATABASE",
            "RUSTDRIVE_REQUIRE_CONFORMANCE",
        ] {
            assert!(
                std::env::var_os(name).is_none(),
                "{name} is set but the database or the object store is not"
            );
        }
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL or RUSTDRIVE_CONFORMANCE_ENDPOINT unset");
        return None;
    };
    Some((db, s3))
}

/// What must not change: the `labels` and `metadata` expansions, each metadata document as
/// its own endpoint returns it (`ETag`, schema version, author and time included), and the
/// annotations, with `onCurrentVersion` left out (it is asserted on its own).
#[derive(Debug, PartialEq)]
struct Snapshot {
    expansions: PartialFile,
    documents: Vec<MetadataDocument>,
    annotations: Vec<Annotation>,
}

async fn snapshot(client: &Client, file: Uuid) -> Snapshot {
    let expansions = client
        .get_file_fields(file, "labels,metadata")
        .await
        .unwrap();
    let mut documents = Vec::new();
    for namespace in [CONTRACT, NOTES] {
        documents.push(client.get_metadata(file, namespace).await.unwrap());
    }
    let annotations = client
        .list_annotations(file, &ListAnnotationsQuery::default())
        .await
        .unwrap()
        .annotations
        .into_iter()
        .map(|a| Annotation {
            on_current_version: false,
            ..a
        })
        .collect();
    Snapshot {
        expansions,
        documents,
        annotations,
    }
}

async fn on_current_version(client: &Client, file: Uuid) -> bool {
    let list = client
        .list_annotations(file, &ListAnnotationsQuery::default())
        .await
        .unwrap();
    assert_eq!(list.annotations.len(), 1);
    list.annotations[0].on_current_version
}

async fn personal_root(client: &Client) -> Uuid {
    let drives = client.list_drives(&PageQuery::default()).await.unwrap();
    drives
        .drives
        .iter()
        .find(|d| d.kind == DriveKind::Personal)
        .expect("a personal drive")
        .root_id
}

async fn upload_version(client: &Client, file: Uuid, text: &'static str) {
    let target = UploadTarget::NewVersion { file_id: file };
    client
        .upload_file(&target, "text/plain", text)
        .await
        .unwrap();
}

async fn content(client: &Client, file: Uuid) -> String {
    let stream = client
        .download(file, &DownloadOptions::default())
        .await
        .unwrap()
        .expect("a body");
    String::from_utf8(stream.bytes().await.unwrap().to_vec()).unwrap()
}

/// Registers the `legal.contract` schema, uploads `contract.txt` and gives it both metadata
/// documents, the `contracts` label and an annotation; returns the file.
async fn annotated_file(admin: &Client, alice: &Client) -> Uuid {
    let schema = json!({
        "type": "object",
        "required": ["status"],
        "properties": {
            "status": {"enum": ["draft", "signed"]},
            "value": {"type": "integer", "minimum": 0}
        }
    });
    let registered = admin
        .register_metadata_schema(&RegisterMetadataSchemaRequest {
            namespace: CONTRACT.into(),
            schema,
        })
        .await
        .unwrap();
    assert_eq!(registered.version, 1);

    let target = UploadTarget::NewFile {
        parent_id: personal_root(alice).await,
        name: "contract.txt".into(),
    };
    let file = alice
        .upload_file(&target, "text/plain", "version one")
        .await
        .unwrap()
        .id;
    let doc = alice
        .put_metadata(
            file,
            CONTRACT,
            &json!({"status": "signed", "value": 12000}),
            None,
        )
        .await
        .unwrap();
    assert_eq!(doc.schema_version, Some(1));
    alice
        .put_metadata(
            file,
            NOTES,
            &json!({"owner": "legal", "tags": ["q4"]}),
            None,
        )
        .await
        .unwrap();
    let label = alice
        .create_label(&CreateLabelRequest {
            name: "contracts".into(),
            color: "#2e7d32".into(),
        })
        .await
        .unwrap();
    alice.attach_label(file, label.id).await.unwrap();
    alice
        .create_annotation(
            file,
            &CreateAnnotationRequest {
                anchor: json!({"type": "text_range", "start": 0, "end": 7}),
                body: json!({"text": "check the parties", "color": "#ffcc00"}),
            },
        )
        .await
        .unwrap();
    file
}

#[tokio::test(flavor = "multi_thread")]
async fn three_versions_and_a_restore_keep_metadata_labels_and_annotations() {
    let Some((admin_url, s3)) = backing_services() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
    let cluster = Cluster::new(&fresh_database(&admin_url), &s3, &issuer.url, dir.path()).await;
    let node = cluster.start("api").await;
    let lifetime = Duration::from_secs(600);
    let admin = Client::new(&node.url())
        .unwrap()
        .with_token(issuer.admin_token("admin-1", ORG, lifetime));
    let alice = Client::new(&node.url())
        .unwrap()
        .with_token(issuer.member_token("alice", ORG, lifetime));

    let file = annotated_file(&admin, &alice).await;
    let before = snapshot(&alice, file).await;
    assert_eq!(before.expansions["labels"][0]["name"], json!("contracts"));
    let metadata: &Value = &before.expansions["metadata"];
    assert_eq!(metadata[CONTRACT]["status"], json!("signed"));
    assert_eq!(metadata[NOTES]["owner"], json!("legal"));
    let first = before.annotations[0].version_id;
    assert!(on_current_version(&alice, file).await);

    for text in ["version two", "version three"] {
        upload_version(&alice, file, text).await;
        assert_eq!(content(&alice, file).await, text);
        assert_eq!(
            snapshot(&alice, file).await,
            before,
            "after uploading {text:?}"
        );
        assert!(!on_current_version(&alice, file).await);
    }

    let restored = alice.restore_version(file, first).await.unwrap();
    assert_eq!(restored.number, 4, "a restore copies into a new version");
    assert!(restored.current);
    assert_eq!(content(&alice, file).await, "version one");
    assert_eq!(snapshot(&alice, file).await, before, "after restoring v1");
    assert!(
        !on_current_version(&alice, file).await,
        "the annotation stays on version 1, which is no longer current"
    );

    // The schema-backed document is still checked against its schema after all of it.
    let err = alice
        .patch_metadata(file, CONTRACT, &json!({"status": "lost"}), None)
        .await
        .unwrap_err();
    assert_eq!(err.status(), Some(422), "{err:?}");
}
