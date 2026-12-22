//! The client against the real `/v1` router over in-memory fakes, served in process on a
//! loopback port. Proves that every operation of `openapi/rustdrive.json` has a client method
//! that reaches its route with a request the route accepts, and that auth failures come back as
//! typed errors.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::collections::BTreeSet;

use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_client::types::access_keys::{AccessKeyKind, CreateAccessKeyRequest};
use rustdrive_client::types::admin::{
    AuditQuery, ListJobsQuery, ShredRequest, ShredTarget, VerifyAuditRequest,
};
use rustdrive_client::types::anchoring::PutAnchoring;
use rustdrive_client::types::annotations::{
    CreateAnnotationRequest, ListAnnotationsQuery, UpdateAnnotationRequest,
};
use rustdrive_client::types::bucket_aliases::CreateBucketAliasRequest;
use rustdrive_client::types::changes::ListChangesQuery;
use rustdrive_client::types::changes::WatchChangesQuery;
use rustdrive_client::types::comments::{
    CreateCommentRequest, ListCommentsQuery, UpdateCommentRequest,
};
use rustdrive_client::types::drives::{
    CreateDriveRequest, DriveRole, PutDriveMemberRequest, UpdateDriveRequest,
};
use rustdrive_client::types::egress::EgressAllowlist;
use rustdrive_client::types::file_requests::{
    CreateFileRequestRequest, RequestUploadQuery, UpdateFileRequestRequest,
};
use rustdrive_client::types::files::{
    CopyFileRequest, CreateFileRequest, CreateKind, ListFilesQuery, TrashQuery, UpdateFileRequest,
};
use rustdrive_client::types::hooks::{
    CreateHookBindingRequest, HookBindingFilter, HookBindingTrigger, TestHookQuery,
    UpdateHookBindingRequest, UploadHookQuery,
};
use rustdrive_client::types::labels::{CreateLabelRequest, UpdateLabelRequest};
use rustdrive_client::types::links::{
    CreateLinkRequest, LinkRole, PublicContentQuery, PublicShareQuery,
};
use rustdrive_client::types::metadata::RegisterMetadataSchemaRequest;
use rustdrive_client::types::sharing::{
    CreateGroupRequest, CreatePermissionRequest, ShareRole, Subject, SubjectType,
    TransferOwnershipRequest, UpdatePermissionRequest,
};
use rustdrive_client::types::sites::{PublishSiteRequest, SiteTarget};
use rustdrive_client::types::storage::{ArchiveRequest, PutRemotePinning};
use rustdrive_client::types::versions::{ListVersionsQuery, UpdateVersionRequest};
use rustdrive_client::types::webhooks::{
    CreateWebhookRequest, ReplayWebhookQuery, UpdateWebhookRequest, WebhookFilter,
};
use rustdrive_client::types::{ErrorCode, PageQuery};
use rustdrive_client::{Client, DownloadOptions, Error, NewUpload, Result, UploadTarget};
use rustdrive_domain::Scope;
use uuid::Uuid;

const MEMBER: &str = "member-token";
const READER: &str = "read-only-token";
const ADMIN: &str = "admin-token";
/// A well-formed public token (32 bytes, base64url) that resolves to nothing.
const PUBLIC_TOKEN: &str = "KioqKioqKioqKioqKioqKioqKioqKioqKioqKioqKio";

/// Serves the api router over fresh fakes; returns its base URL.
async fn serve() -> String {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    auth.insert(MEMBER, world.ctx("alice"));
    let mut reader = world.ctx("bob");
    reader.scopes = BTreeSet::from([Scope::Read]);
    auth.insert(READER, reader);
    auth.insert(ADMIN, world.admin_ctx("root"));
    support::serve(world.services, auth).await
}

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

fn list_files_query() -> ListFilesQuery {
    ListFilesQuery {
        parent_id: Some(id(9)),
        ..ListFilesQuery::default()
    }
}

/// Calls the file and trash operations; each result is labeled with the operation ID it
/// exercises.
async fn file_calls(c: &Client) -> Vec<(&'static str, Result<()>)> {
    let folder = CreateFileRequest {
        name: "Reports".into(),
        parent_id: id(9),
        kind: CreateKind::Folder,
        shortcut_target_id: None,
        description: None,
    };
    let rename = UpdateFileRequest {
        name: Some("b".into()),
        ..Default::default()
    };
    let trash = TrashQuery {
        drive_id: id(4),
        page_size: None,
        page_token: None,
    };
    vec![
        (
            "listFiles",
            c.list_files(&list_files_query()).await.map(drop),
        ),
        (
            "createFile",
            c.create_file(&folder, Some("k1")).await.map(drop),
        ),
        ("getFile", c.get_file(id(1)).await.map(drop)),
        (
            "updateFile",
            c.update_file(id(1), &rename, Some("\"e1\""))
                .await
                .map(drop),
        ),
        ("deleteFile", c.delete_file(id(1)).await),
        (
            "copyFile",
            c.copy_file(id(1), &CopyFileRequest::default(), None)
                .await
                .map(drop),
        ),
        ("trashFile", c.trash_file(id(1)).await.map(drop)),
        ("restoreFile", c.restore_file(id(1)).await.map(drop)),
        ("listTrash", c.list_trash(&trash).await.map(drop)),
        ("emptyTrash", c.empty_trash(id(4)).await.map(drop)),
    ]
}

/// Calls the content operations: simple upload, download and the tus upload.
async fn content_calls(c: &Client) -> Vec<(&'static str, Result<()>)> {
    let target = UploadTarget::NewFile {
        parent_id: id(9),
        name: "a.txt".into(),
    };
    let upload = NewUpload {
        target: target.clone(),
        length: 5,
        mime_type: Some("text/plain".into()),
    };
    let download = DownloadOptions::default();
    vec![
        (
            "createFile",
            c.upload_file(&target, "text/plain", "hello")
                .await
                .map(drop),
        ),
        ("downloadFile", c.download(id(1), &download).await.map(drop)),
        (
            "getFileThumbnail",
            c.file_thumbnail(id(1), None).await.map(drop),
        ),
        ("getFileInsights", c.file_insights(id(1)).await.map(drop)),
        (
            "requestFileInsights",
            c.request_file_insights(id(1)).await.map(drop),
        ),
        ("deleteFileInsights", c.delete_file_insights(id(1)).await),
        ("uploadOptions", c.upload_options().await.map(drop)),
        ("createUpload", c.create_upload(&upload).await.map(drop)),
        ("uploadOffset", c.upload_offset(id(3)).await.map(drop)),
        (
            "appendChunk",
            c.append_chunk(id(3), 0, "hello").await.map(drop),
        ),
        ("terminateUpload", c.terminate_upload(id(3)).await),
    ]
}

/// Calls the version, drive and change-feed operations.
async fn drive_calls(c: &Client) -> Vec<(&'static str, Result<()>)> {
    let label = UpdateVersionRequest {
        label: Some("final".into()),
        keep_forever: None,
    };
    let start = c.start_cursor().await;
    let changes = ListChangesQuery {
        cursor: start.as_ref().map(|s| s.cursor.clone()).unwrap_or_default(),
        drive_id: None,
        page_size: None,
    };
    let page = PageQuery::default();
    let member = PutDriveMemberRequest {
        role: DriveRole::Member,
    };
    let rename = UpdateDriveRequest {
        name: Some("Team 2".into()),
    };
    let team = CreateDriveRequest {
        name: "Team".into(),
    };
    vec![
        (
            "listVersions",
            c.list_versions(id(1), &ListVersionsQuery::default())
                .await
                .map(drop),
        ),
        ("getVersion", c.get_version(id(1), id(2)).await.map(drop)),
        (
            "updateVersion",
            c.update_version(id(1), id(2), &label).await.map(drop),
        ),
        ("deleteVersion", c.delete_version(id(1), id(2)).await),
        (
            "restoreVersion",
            c.restore_version(id(1), id(2)).await.map(drop),
        ),
        ("listDrives", c.list_drives(&page).await.map(drop)),
        ("createDrive", c.create_drive(&team, None).await.map(drop)),
        ("getDrive", c.get_drive(id(4)).await.map(drop)),
        (
            "updateDrive",
            c.update_drive(id(4), &rename).await.map(drop),
        ),
        (
            "listDriveMembers",
            c.list_drive_members(id(4), &page).await.map(drop),
        ),
        (
            "putDriveMember",
            c.put_drive_member(id(4), "carol", &member).await.map(drop),
        ),
        (
            "removeDriveMember",
            c.remove_drive_member(id(4), "carol").await,
        ),
        ("startCursor", start.map(drop)),
        ("listChanges", c.list_changes(&changes).await.map(drop)),
    ]
}

/// Calls the admin operations.
async fn admin_calls(c: &Client) -> Vec<(&'static str, Result<()>)> {
    let audit = AuditQuery::default();
    let shred = ShredRequest {
        target: ShredTarget::Blob,
        version_id: Some(id(2)),
        confirm_tenant_id: None,
    };
    vec![
        ("listAudit", c.list_audit(&audit).await.map(drop)),
        ("exportAudit", c.export_audit(&audit).await.map(drop)),
        (
            "verifyAudit",
            c.verify_audit(&VerifyAuditRequest::default())
                .await
                .map(drop),
        ),
        (
            "listJobs",
            c.list_jobs(&ListJobsQuery::default()).await.map(drop),
        ),
        ("requeueJob", c.requeue_job(id(5)).await.map(drop)),
        ("keyStatus", c.key_status().await.map(drop)),
        ("rotateKeys", c.rotate_keys().await.map(drop)),
        ("shredKeys", c.shred_keys(&shred).await),
    ]
}

/// Calls the grant, ownership and shared-with-me operations.
async fn sharing_calls(c: &Client) -> Vec<(&'static str, Result<()>)> {
    let grant = CreatePermissionRequest {
        subject: Subject {
            kind: SubjectType::User,
            id: "carol".into(),
        },
        role: ShareRole::Editor,
    };
    let change = UpdatePermissionRequest {
        role: ShareRole::Viewer,
    };
    let transfer = TransferOwnershipRequest {
        new_owner: "carol".into(),
        previous_owner_role: None,
    };
    let page = PageQuery::default();
    vec![
        (
            "listPermissions",
            c.list_permissions(id(1), &page).await.map(drop),
        ),
        (
            "createPermission",
            c.create_permission(id(1), &grant).await.map(drop),
        ),
        (
            "updatePermission",
            c.update_permission(id(1), id(6), &change).await.map(drop),
        ),
        ("deletePermission", c.delete_permission(id(1), id(6)).await),
        (
            "transferOwnership",
            c.transfer_ownership(id(1), &transfer).await.map(drop),
        ),
        (
            "listSharedWithMe",
            c.list_shared_with_me(&page).await.map(drop),
        ),
    ]
}

/// Calls the share-link operations, managed and public.
async fn link_calls(c: &Client) -> Vec<(&'static str, Result<()>)> {
    let link = CreateLinkRequest {
        role: LinkRole::View,
        expires_at: None,
        password: Some("hunter2".into()),
        max_downloads: Some(3),
    };
    let open = PublicShareQuery {
        node_id: Some(id(1)),
        ..PublicShareQuery::default()
    };
    vec![
        (
            "listLinks",
            c.list_links(id(1), &PageQuery::default()).await.map(drop),
        ),
        ("createLink", c.create_link(id(1), &link).await.map(drop)),
        ("revokeLink", c.revoke_link(id(7)).await),
        (
            "openLink",
            c.open_link(PUBLIC_TOKEN, Some("hunter2"), &open)
                .await
                .map(drop),
        ),
        (
            "downloadLinkContent",
            c.download_link_content(PUBLIC_TOKEN, None, &PublicContentQuery::default())
                .await
                .map(drop),
        ),
        (
            "getLinkThumbnail",
            c.link_thumbnail(PUBLIC_TOKEN, None, &PublicContentQuery::default())
                .await
                .map(drop),
        ),
    ]
}

/// Calls the file-request operations, managed and public.
async fn request_calls(c: &Client) -> Vec<(&'static str, Result<()>)> {
    let create = CreateFileRequestRequest {
        title: "Receipts".into(),
        ..CreateFileRequestRequest::default()
    };
    let close = UpdateFileRequestRequest {
        closed: Some(true),
        ..UpdateFileRequestRequest::default()
    };
    vec![
        (
            "listFileRequests",
            c.list_file_requests(id(9), &PageQuery::default())
                .await
                .map(drop),
        ),
        (
            "createFileRequest",
            c.create_file_request(id(9), &create).await.map(drop),
        ),
        (
            "updateFileRequest",
            c.update_file_request(id(8), &close).await.map(drop),
        ),
        ("deleteFileRequest", c.delete_file_request(id(8)).await),
        (
            "openFileRequest",
            c.open_file_request(PUBLIC_TOKEN).await.map(drop),
        ),
        (
            "uploadToFileRequest",
            c.upload_to_file_request(PUBLIC_TOKEN, &upload_query(), "hello")
                .await
                .map(drop),
        ),
    ]
}

fn upload_query() -> RequestUploadQuery {
    RequestUploadQuery {
        name: "a.txt".into(),
        uploader_name: Some("Dana".into()),
    }
}

/// Calls the group administration operations.
async fn group_calls(c: &Client) -> Vec<(&'static str, Result<()>)> {
    let page = PageQuery::default();
    let group = CreateGroupRequest {
        name: "Finance".into(),
    };
    vec![
        ("listGroups", c.list_groups(&page).await.map(drop)),
        ("createGroup", c.create_group(&group).await.map(drop)),
        ("deleteGroup", c.delete_group(id(10)).await),
        (
            "listGroupMembers",
            c.list_group_members(id(10), &page).await.map(drop),
        ),
        (
            "putGroupMember",
            c.put_group_member(id(10), "carol").await.map(drop),
        ),
        (
            "removeGroupMember",
            c.remove_group_member(id(10), "carol").await,
        ),
    ]
}

/// Calls the phase-3 metadata, schema and label operations.
async fn metadata_calls(c: &Client, admin: &Client) -> Vec<(&'static str, Result<()>)> {
    let page = PageQuery::default();
    let doc = serde_json::json!({"status": "signed"});
    let ns = "legal.contract";
    let schema = RegisterMetadataSchemaRequest {
        namespace: ns.into(),
        schema: serde_json::json!({"type": "object"}),
    };
    let label = CreateLabelRequest {
        name: "finance".into(),
        color: "#2e7d32".into(),
    };
    let recolor = UpdateLabelRequest {
        color: Some("#000000".into()),
        ..UpdateLabelRequest::default()
    };
    let search = ListFilesQuery {
        q: Some("label:finance AND metadata.legal.contract.status = \"signed\"".into()),
        ..ListFilesQuery::default()
    };
    vec![
        ("listFiles", c.search_files(&search).await.map(drop)),
        ("getMetadata", c.get_metadata(id(1), ns).await.map(drop)),
        (
            "putMetadata",
            c.put_metadata(id(1), ns, &doc, None).await.map(drop),
        ),
        (
            "patchMetadata",
            c.patch_metadata(id(1), ns, &doc, Some("\"r1\""))
                .await
                .map(drop),
        ),
        ("deleteMetadata", c.delete_metadata(id(1), ns, None).await),
        (
            "registerMetadataSchema",
            admin.register_metadata_schema(&schema).await.map(drop),
        ),
        (
            "listMetadataSchemas",
            c.list_metadata_schemas(&page).await.map(drop),
        ),
        (
            "getMetadataSchema",
            c.get_metadata_schema(ns, Some(1)).await.map(drop),
        ),
        ("listLabels", c.list_labels(&page).await.map(drop)),
        ("createLabel", c.create_label(&label).await.map(drop)),
        (
            "updateLabel",
            admin.update_label(id(10), &recolor).await.map(drop),
        ),
        ("deleteLabel", admin.delete_label(id(10)).await),
        ("attachLabel", c.attach_label(id(1), id(10)).await),
        ("detachLabel", c.detach_label(id(1), id(10)).await),
    ]
}

/// Calls the phase-3 annotation and comment operations.
async fn annotation_calls(c: &Client) -> Vec<(&'static str, Result<()>)> {
    let anchor =
        serde_json::json!({"type": "bbox", "page": 1, "x": 0.1, "y": 0.1, "w": 0.2, "h": 0.2});
    let annotation = CreateAnnotationRequest {
        anchor: anchor.clone(),
        body: serde_json::json!({"text": "typo"}),
    };
    let resolve = UpdateAnnotationRequest {
        resolved: Some(true),
        ..UpdateAnnotationRequest::default()
    };
    let comment = CreateCommentRequest {
        body: "Looks good @bob".into(),
        anchor: Some(anchor),
        parent_id: None,
    };
    let edit = UpdateCommentRequest {
        body: Some("Looks great".into()),
        ..UpdateCommentRequest::default()
    };
    let resolved = ListAnnotationsQuery {
        resolved: Some(false),
        ..ListAnnotationsQuery::default()
    };
    vec![
        (
            "listAnnotations",
            c.list_annotations(id(1), &resolved).await.map(drop),
        ),
        (
            "createAnnotation",
            c.create_annotation(id(1), &annotation).await.map(drop),
        ),
        (
            "getAnnotation",
            c.get_annotation(id(1), id(11)).await.map(drop),
        ),
        (
            "updateAnnotation",
            c.update_annotation(id(1), id(11), &resolve).await.map(drop),
        ),
        ("deleteAnnotation", c.delete_annotation(id(1), id(11)).await),
        (
            "listComments",
            c.list_comments(id(1), &ListCommentsQuery::default())
                .await
                .map(drop),
        ),
        (
            "createComment",
            c.create_comment(id(1), &comment).await.map(drop),
        ),
        ("getComment", c.get_comment(id(1), id(12)).await.map(drop)),
        (
            "updateComment",
            c.update_comment(id(1), id(12), &edit).await.map(drop),
        ),
        ("deleteComment", c.delete_comment(id(1), id(12)).await),
    ]
}

/// Calls the phase-4a access-key and bucket-alias operations.
async fn protocol_calls(c: &Client, admin: &Client) -> Vec<(&'static str, Result<()>)> {
    let key = CreateAccessKeyRequest {
        kind: AccessKeyKind::S3,
        label: "backup".into(),
        read_only: true,
        root_id: Some(id(1)),
        expires_at: None,
    };
    let alias = CreateBucketAliasRequest {
        name: "invoices".into(),
        folder_id: id(1),
    };
    let page = PageQuery::default();
    vec![
        ("createAccessKey", c.create_access_key(&key).await.map(drop)),
        ("listAccessKeys", c.list_access_keys(&page).await.map(drop)),
        (
            "revokeAccessKey",
            c.revoke_access_key("RDKABCDEFGHIJKLMNOPQ").await,
        ),
        (
            "listBucketAliases",
            admin.list_bucket_aliases(&page).await.map(drop),
        ),
        (
            "createBucketAlias",
            admin.create_bucket_alias(&alias).await.map(drop),
        ),
        (
            "deleteBucketAlias",
            admin.delete_bucket_alias("invoices").await,
        ),
    ]
}

/// Calls the phase-5 change stream and webhook operations (contract stubs until their wave-2
/// streams land).
async fn phase_five_calls(admin: &Client) -> Vec<(&'static str, Result<()>)> {
    let page = PageQuery::default();
    let webhook = CreateWebhookRequest {
        target_url: "https://hooks.example.com/rd".into(),
        filter: WebhookFilter::default(),
    };
    let disable = UpdateWebhookRequest {
        active: Some(false),
        ..UpdateWebhookRequest::default()
    };
    let replay = ReplayWebhookQuery { from: "c".into() };
    let mut calls = vec![
        (
            "watchChanges",
            admin
                .watch_changes(&WatchChangesQuery::default(), None)
                .await
                .map(drop),
        ),
        ("listWebhooks", admin.list_webhooks(&page).await.map(drop)),
        (
            "createWebhook",
            admin.create_webhook(&webhook).await.map(drop),
        ),
        ("getWebhook", admin.get_webhook(id(12)).await.map(drop)),
        (
            "updateWebhook",
            admin.update_webhook(id(12), &disable).await.map(drop),
        ),
        ("deleteWebhook", admin.delete_webhook(id(12)).await),
        (
            "listWebhookDeliveries",
            admin.list_webhook_deliveries(id(12), &page).await.map(drop),
        ),
        ("replayWebhook", admin.replay_webhook(id(12), &replay).await),
    ];
    calls.extend(hook_calls(admin).await);
    calls
}

/// Calls the phase-5 hook, binding and egress operations.
async fn hook_calls(admin: &Client) -> Vec<(&'static str, Result<()>)> {
    let page = PageQuery::default();
    let upload = UploadHookQuery {
        name: "exif_extractor".into(),
    };
    let test = TestHookQuery {
        name: "a.jpg".into(),
        mime_type: Some("image/jpeg".into()),
    };
    let binding = CreateHookBindingRequest {
        component_id: id(13),
        trigger: HookBindingTrigger::PostCommit,
        filter: HookBindingFilter::default(),
        priority: 0,
        enabled: true,
        fail_open: false,
    };
    let enable = UpdateHookBindingRequest {
        enabled: Some(true),
        ..UpdateHookBindingRequest::default()
    };
    let allowlist = EgressAllowlist { hosts: None };
    vec![
        (
            "uploadHookComponent",
            admin
                .upload_hook_component(&upload, &b"\0asm"[..])
                .await
                .map(drop),
        ),
        (
            "listHookComponents",
            admin.list_hook_components(&page).await.map(drop),
        ),
        (
            "getHookComponent",
            admin.get_hook_component(id(13)).await.map(drop),
        ),
        (
            "testHookComponent",
            admin
                .test_hook_component(id(13), &test, "sample")
                .await
                .map(drop),
        ),
        (
            "listHookRuns",
            admin.list_hook_runs(id(13), &page).await.map(drop),
        ),
        (
            "listHookBindings",
            admin.list_hook_bindings(&page).await.map(drop),
        ),
        (
            "createHookBinding",
            admin.create_hook_binding(&binding).await.map(drop),
        ),
        (
            "updateHookBinding",
            admin.update_hook_binding(id(14), &enable).await.map(drop),
        ),
        ("deleteHookBinding", admin.delete_hook_binding(id(14)).await),
        (
            "getEgressAllowlist",
            admin.get_egress_allowlist().await.map(drop),
        ),
        (
            "putEgressAllowlist",
            admin.put_egress_allowlist(&allowlist).await.map(drop),
        ),
    ]
}

/// Calls the operator operations. No token here holds `drive.operator.read`, so each answers
/// 403; `tests/operator.rs` reads them as an operator.
async fn operator_calls(admin: &Client) -> Vec<(&'static str, Result<()>)> {
    use rustdrive_client::types::operator::{
        OperatorMovesQuery, OperatorSnapshotsQuery, OperatorTenantsQuery, OperatorUsageQuery,
    };
    vec![
        (
            "getOperatorOverview",
            admin.operator_overview().await.map(drop),
        ),
        (
            "listOperatorShards",
            admin.operator_shards().await.map(drop),
        ),
        (
            "listOperatorTenants",
            admin
                .operator_tenants(&OperatorTenantsQuery::default())
                .await
                .map(drop),
        ),
        (
            "getOperatorTenant",
            admin.operator_tenant("acme").await.map(drop),
        ),
        (
            "listOperatorMoves",
            admin
                .operator_moves(&OperatorMovesQuery::default())
                .await
                .map(drop),
        ),
        (
            "getOperatorMove",
            admin.operator_move(id(1)).await.map(drop),
        ),
        (
            "getOperatorUsage",
            admin
                .operator_usage(&OperatorUsageQuery::default())
                .await
                .map(drop),
        ),
        (
            "getOperatorUsageSnapshots",
            admin
                .operator_usage_snapshots(&OperatorSnapshotsQuery::default())
                .await
                .map(drop),
        ),
        ("getOperatorJobs", admin.operator_jobs().await.map(drop)),
    ]
}

/// Calls the phase-6 storage, publishing and settings operations (contract stubs until their
/// wave-2 streams land).
async fn phase_six_calls(admin: &Client) -> Vec<(&'static str, Result<()>)> {
    let page = PageQuery::default();
    let publish = PublishSiteRequest {
        target: SiteTarget::Rustdrive,
        slug: "handbook".into(),
        custom_domain: None,
        spa_fallback: false,
        listings: false,
        csp: None,
        arns_name: None,
        confirmation_token: None,
    };
    let remote = PutRemotePinning {
        endpoint: "https://pins.example.com".into(),
        token: Some("t".into()),
        enabled: true,
    };
    let anchoring = PutAnchoring {
        enabled: true,
        interval_minutes: 60,
    };
    vec![
        ("pinFile", admin.pin_file(id(15)).await.map(drop)),
        ("unpinFile", admin.unpin_file(id(15)).await.map(drop)),
        (
            "getFileStorage",
            admin.get_file_storage(id(15)).await.map(drop),
        ),
        (
            "archiveFile",
            admin
                .archive_file(id(15), &ArchiveRequest::default())
                .await
                .map(drop),
        ),
        (
            "publishSite",
            admin.publish_site(id(16), &publish).await.map(drop),
        ),
        (
            "getFolderSite",
            admin.get_folder_site(id(16)).await.map(drop),
        ),
        (
            "unpublishSite",
            admin.unpublish_site(id(16)).await.map(drop),
        ),
        ("listSites", admin.list_sites(&page).await.map(drop)),
        (
            "getRemotePinning",
            admin.get_remote_pinning().await.map(drop),
        ),
        (
            "putRemotePinning",
            admin.put_remote_pinning(&remote).await.map(drop),
        ),
        ("getCredits", admin.get_credits(&page).await.map(drop)),
        (
            "getAuditAnchoring",
            admin.get_audit_anchoring(&page).await.map(drop),
        ),
        (
            "putAuditAnchoring",
            admin.put_audit_anchoring(&anchoring).await.map(drop),
        ),
    ]
}

/// Retention policies and legal holds.
async fn retention_calls(admin: &Client) -> Vec<(&'static str, Result<()>)> {
    use rustdrive_client::types::legal_holds::{
        AddHoldTargetsRequest, HoldOn, ListHoldsQuery, PlaceHoldRequest, ReleaseHoldRequest,
    };
    use rustdrive_client::types::retention::{
        PreviewRetentionRequest, PutRetentionPolicyRequest, RetentionRules, TENANT_SCOPE,
    };
    let rules = RetentionRules {
        version_keep_last: Some(5),
        ..RetentionRules::default()
    };
    let preview = PreviewRetentionRequest {
        scope: TENANT_SCOPE.into(),
        rules,
    };
    let change = PutRetentionPolicyRequest {
        rules,
        confirmation_token: Some("dG9rZW4".into()),
    };
    let targets = vec![HoldOn::NodeId(id(1)), HoldOn::User("carol".into())];
    let place = PlaceHoldRequest {
        name: "Case 7".into(),
        reason: "litigation".into(),
        targets: targets.clone(),
    };
    let release = ReleaseHoldRequest {
        reason: "settled".into(),
        confirm_name: "Case 7".into(),
    };
    let (c, folder, page) = (admin, id(9).to_string(), PageQuery::default());
    vec![
        (
            "listRetentionPolicies",
            c.list_retention_policies().await.map(drop),
        ),
        (
            "getRetentionPolicy",
            c.get_retention_policy(&folder).await.map(drop),
        ),
        (
            "previewRetentionPolicy",
            c.preview_retention_policy(&preview).await.map(drop),
        ),
        (
            "putRetentionPolicy",
            c.put_retention_policy(&folder, &change).await.map(drop),
        ),
        (
            "cancelRetentionChange",
            c.cancel_retention_change(TENANT_SCOPE).await.map(drop),
        ),
        (
            "listLegalHolds",
            c.list_legal_holds(&ListHoldsQuery::default())
                .await
                .map(drop),
        ),
        ("placeLegalHold", c.place_legal_hold(&place).await.map(drop)),
        ("getLegalHold", c.get_legal_hold(id(11)).await.map(drop)),
        (
            "listLegalHoldTargets",
            c.list_legal_hold_targets(id(11), &page).await.map(drop),
        ),
        (
            "addLegalHoldTargets",
            c.add_legal_hold_targets(id(11), &AddHoldTargetsRequest { targets })
                .await
                .map(drop),
        ),
        (
            "releaseLegalHold",
            c.release_legal_hold(id(11), &release).await.map(drop),
        ),
    ]
}

/// Storage usage (quotas): the member's view and the tenant admin's routes.
async fn usage_calls(member: &Client, admin: &Client) -> Vec<(&'static str, Result<()>)> {
    use rustdrive_client::types::usage::{ListUserUsageQuery, PutCapRequest, SnapshotQuery};
    let cap = PutCapRequest { cap_bytes: 5 };
    vec![
        ("getUsage", member.get_usage().await.map(drop)),
        ("getAdminUsage", admin.get_admin_usage().await.map(drop)),
        (
            "listUserUsage",
            admin
                .list_user_usage(&ListUserUsageQuery::default())
                .await
                .map(drop),
        ),
        (
            "putUserCap",
            admin.put_user_cap("bob", &cap).await.map(drop),
        ),
        (
            "deleteUserCap",
            admin.delete_user_cap("bob").await.map(drop),
        ),
        ("refreshPlan", admin.refresh_plan().await.map(drop)),
        (
            "listUsageSnapshots",
            admin
                .list_usage_snapshots(&SnapshotQuery::default())
                .await
                .map(drop),
        ),
    ]
}

/// The organization's consent to AI processing.
async fn ai_calls(admin: &Client) -> Vec<(&'static str, Result<()>)> {
    let withdraw = rustdrive_client::types::insights::PutAdminAi {
        enabled: false,
        provider_id: None,
        notice_sha256: None,
    };
    vec![
        ("getAdminAi", admin.get_admin_ai().await.map(drop)),
        ("putAdminAi", admin.put_admin_ai(&withdraw).await.map(drop)),
    ]
}

/// The call reached its route and the route accepted the request. Routes answer for real, which
/// on these placeholder IDs is often a domain error such as `not_found`; 501 `not_implemented`
/// (a bare 501 for `HEAD`) is tolerated only for future contract-first stubs. What must not happen is
/// an answer that blames the request shape or auth, or a success the client cannot decode: that
/// means the client and the contract disagree.
fn assert_reaches_route(operation: &str, result: &Result<()>) {
    match result {
        Ok(()) => {}
        Err(Error::Api(e)) => assert!(
            !matches!(
                e.problem.code,
                ErrorCode::InvalidRequest
                    | ErrorCode::UnsupportedMediaType
                    | ErrorCode::Unauthenticated
                    | ErrorCode::InsufficientScope
            ),
            "{operation}: the route rejected the client's request: {e:?}"
        ),
        // HEAD answers carry no problem body, so only the status tells what happened.
        Err(Error::UnexpectedStatus { status, body }) if operation == "uploadOffset" => {
            assert!(body.is_empty(), "HEAD answers carry no body");
            assert!(
                !matches!(status, 400 | 401 | 403 | 415),
                "{operation}: the route rejected the client's request: {status}"
            );
        }
        other => panic!("{operation}: expected the route's answer, got {other:?}"),
    }
}

#[tokio::test]
async fn every_documented_operation_reaches_its_route() {
    let base = serve().await;
    let member = Client::new(&base).unwrap().with_token(MEMBER);
    let admin = Client::new(&base).unwrap().with_token(ADMIN);

    let mut calls = file_calls(&member).await;
    calls.extend(content_calls(&member).await);
    calls.extend(drive_calls(&member).await);
    calls.extend(admin_calls(&admin).await);
    calls.extend(sharing_calls(&member).await);
    calls.extend(link_calls(&member).await);
    calls.extend(request_calls(&member).await);
    calls.extend(group_calls(&admin).await);
    calls.extend(metadata_calls(&member, &admin).await);
    calls.extend(annotation_calls(&member).await);
    calls.extend(protocol_calls(&member, &admin).await);
    calls.extend(phase_five_calls(&admin).await);
    calls.extend(phase_six_calls(&admin).await);
    calls.extend(operator_calls(&admin).await);
    calls.push(("getMe", member.get_me().await.map(drop)));
    calls.extend(usage_calls(&member, &admin).await);
    calls.extend(ai_calls(&admin).await);
    calls.extend(retention_calls(&admin).await);

    for (operation, result) in &calls {
        assert_reaches_route(operation, result);
    }
    let called: BTreeSet<String> = calls.iter().map(|(op, _)| (*op).to_owned()).collect();
    assert_eq!(
        called,
        support::documented_operations(),
        "the client must cover exactly the documented operations"
    );
}

/// A client without a token reaches every operation that needs none: the public share-link and
/// file-request routes, and the tus capabilities.
#[tokio::test]
async fn public_operations_need_no_bearer_token() {
    let base = serve().await;
    let anonymous = Client::new(&base).unwrap();
    let calls = [
        ("uploadOptions", anonymous.upload_options().await.map(drop)),
        (
            "openLink",
            anonymous
                .open_link(PUBLIC_TOKEN, None, &PublicShareQuery::default())
                .await
                .map(drop),
        ),
        (
            "downloadLinkContent",
            anonymous
                .download_link_content(PUBLIC_TOKEN, None, &PublicContentQuery::default())
                .await
                .map(drop),
        ),
        (
            "getLinkThumbnail",
            anonymous
                .link_thumbnail(PUBLIC_TOKEN, None, &PublicContentQuery::default())
                .await
                .map(drop),
        ),
        (
            "openFileRequest",
            anonymous.open_file_request(PUBLIC_TOKEN).await.map(drop),
        ),
        (
            "uploadToFileRequest",
            anonymous
                .upload_to_file_request(PUBLIC_TOKEN, &upload_query(), "hello")
                .await
                .map(drop),
        ),
    ];
    for (operation, result) in &calls {
        assert_reaches_route(operation, result);
    }
    let public: BTreeSet<String> = calls.iter().map(|(op, _)| (*op).to_owned()).collect();
    assert_eq!(public, support::public_operations());
}

/// A path segment that is not a public token answers 404, like an unknown token; a dot segment,
/// which URL building would drop, is refused before any request.
#[tokio::test]
async fn malformed_public_tokens_are_refused() {
    let base = serve().await;
    let c = Client::new(&base).unwrap();
    let err = c
        .open_link("not-a-token", None, &PublicShareQuery::default())
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some(ErrorCode::NotFound));
    let err = c.open_file_request("..").await.unwrap_err();
    assert!(matches!(err, Error::InvalidRequest(_)), "{err:?}");
}

#[tokio::test]
async fn partial_and_conditional_reads_reach_their_routes() {
    let base = serve().await;
    let c = Client::new(&base).unwrap().with_token(MEMBER);
    let fields = ListFilesQuery {
        fields: Some("id,name".into()),
        ..list_files_query()
    };
    let results = [
        c.get_file_fields(id(1), "id,name").await.map(drop),
        c.get_file_if_none_match(id(1), "\"e1\"").await.map(drop),
        c.list_files_fields(&fields).await.map(drop),
    ];
    for result in &results {
        assert_reaches_route("getFile/listFiles", result);
    }
}

#[tokio::test]
async fn missing_token_is_unauthenticated() {
    let base = serve().await;
    let err = Client::new(&base)
        .unwrap()
        .get_file(id(1))
        .await
        .unwrap_err();
    assert_eq!(err.status(), Some(401));
    assert_eq!(err.code(), Some(ErrorCode::Unauthenticated));
}

#[tokio::test]
async fn unknown_token_is_unauthenticated() {
    let base = serve().await;
    let c = Client::new(&base).unwrap().with_token("nope");
    let err = c.list_drives(&PageQuery::default()).await.unwrap_err();
    assert_eq!(err.code(), Some(ErrorCode::Unauthenticated));
}

#[tokio::test]
async fn read_only_token_cannot_write() {
    let base = serve().await;
    let c = Client::new(&base).unwrap().with_token(READER);
    let err = c.trash_file(id(1)).await.unwrap_err();
    assert_eq!(err.status(), Some(403));
    assert_eq!(err.code(), Some(ErrorCode::InsufficientScope));
}

#[tokio::test]
async fn member_token_cannot_use_admin_endpoints() {
    let base = serve().await;
    let c = Client::new(&base).unwrap().with_token(MEMBER);
    let err = c.key_status().await.unwrap_err();
    assert_eq!(err.status(), Some(403));
    assert_eq!(err.code(), Some(ErrorCode::InsufficientScope));
}
