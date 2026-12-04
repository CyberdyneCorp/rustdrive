//! The client against the real `/v1` router (implemented routes and 501 stubs over in-memory fakes),
//! served in process on a loopback port. Proves that every operation of
//! `openapi/rustdrive.json` has a client method that reaches its route with a request the route
//! accepts, and that auth failures come back as typed errors.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::collections::BTreeSet;

use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_client::types::admin::{
    AuditQuery, ListJobsQuery, ShredRequest, ShredTarget, VerifyAuditRequest,
};
use rustdrive_client::types::changes::ListChangesQuery;
use rustdrive_client::types::drives::{
    CreateDriveRequest, DriveRole, PutDriveMemberRequest, UpdateDriveRequest,
};
use rustdrive_client::types::files::{
    CopyFileRequest, CreateFileRequest, CreateKind, ListFilesQuery, TrashQuery, UpdateFileRequest,
};
use rustdrive_client::types::versions::{ListVersionsQuery, UpdateVersionRequest};
use rustdrive_client::types::{ErrorCode, PageQuery};
use rustdrive_client::{Client, DownloadOptions, Error, NewUpload, Result, UploadTarget};
use rustdrive_domain::Scope;
use uuid::Uuid;

const MEMBER: &str = "member-token";
const READER: &str = "read-only-token";
const ADMIN: &str = "admin-token";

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
        parent_id: id(9),
        order_by: None,
        descending: None,
        folders_first: None,
        trashed: None,
        page_size: None,
        page_token: None,
        fields: None,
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
        ("emptyTrash", c.empty_trash(id(4)).await),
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

/// The call reached its route and the route accepted the request. Routes still stubbed answer
/// 501 `not_implemented` (a bare 501 for `HEAD`); implemented routes answer for real, which on
/// these placeholder IDs is often a domain error such as `not_found`. What must not happen is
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

    for (operation, result) in &calls {
        assert_reaches_route(operation, result);
    }
    let called: BTreeSet<String> = calls.iter().map(|(op, _)| (*op).to_owned()).collect();
    let pending: BTreeSet<String> = PENDING_CLIENT_METHODS
        .iter()
        .map(|(op, _)| (*op).to_owned())
        .collect();
    assert!(
        called.is_disjoint(&pending),
        "an operation with a client method is no longer pending: {:?}",
        called.intersection(&pending).collect::<Vec<_>>()
    );
    assert_eq!(
        &called | &pending,
        support::documented_operations(),
        "the client must cover exactly the documented operations, or list them as pending"
    );
}

/// Documented phase-2 operations whose client method lands with the stream that implements
/// them; each stream moves its entries into the calls above. A new operation missing from both
/// fails the test.
const PENDING_CLIENT_METHODS: &[(&str, &str)] = &[
    ("listPermissions", "W3-SHARING"),
    ("createPermission", "W3-SHARING"),
    ("updatePermission", "W3-SHARING"),
    ("deletePermission", "W3-SHARING"),
    ("transferOwnership", "W3-SHARING"),
    ("listSharedWithMe", "W3-SHARING"),
    ("listGroups", "W3-SHARING"),
    ("createGroup", "W3-SHARING"),
    ("deleteGroup", "W3-SHARING"),
    ("listGroupMembers", "W3-SHARING"),
    ("putGroupMember", "W3-SHARING"),
    ("removeGroupMember", "W3-SHARING"),
    ("listLinks", "W3-LINKS"),
    ("createLink", "W3-LINKS"),
    ("revokeLink", "W3-LINKS"),
    ("openLink", "W3-LINKS"),
    ("downloadLinkContent", "W3-LINKS"),
    ("listFileRequests", "W3-REQUESTS"),
    ("createFileRequest", "W3-REQUESTS"),
    ("updateFileRequest", "W3-REQUESTS"),
    ("deleteFileRequest", "W3-REQUESTS"),
    ("openFileRequest", "W3-REQUESTS"),
    ("uploadToFileRequest", "W3-REQUESTS"),
];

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
