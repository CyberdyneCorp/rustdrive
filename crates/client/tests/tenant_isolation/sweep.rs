//! One outsider's calls of every operation with tenant A's IDs, and what each answer must be.

use std::collections::BTreeSet;
use std::fmt::Debug;

use rustdrive_client::types::admin::{
    AuditQuery, ListJobsQuery, ShredRequest, ShredTarget, VerifyAuditRequest,
};
use rustdrive_client::types::changes::ListChangesQuery;
use rustdrive_client::types::drives::{
    CreateDriveRequest, DriveKind, DriveRole, PutDriveMemberRequest, UpdateDriveRequest,
};
use rustdrive_client::types::files::{
    CopyFileRequest, CreateFileRequest, CreateKind, ListFilesQuery, TrashQuery, UpdateFileRequest,
};
use rustdrive_client::types::versions::{ListVersionsQuery, UpdateVersionRequest};
use rustdrive_client::types::{ErrorCode, PageQuery, Problem};
use rustdrive_client::{
    ApiError, ByteStream, Client, DownloadOptions, Error, NewUpload, Result, UploadTarget,
};
use uuid::Uuid;

use crate::tenant_a::{FOLDER, IDEMPOTENCY_KEY, Markers, TenantA, children, folder};

mod insights;
mod links;
mod metadata;
mod operator;
mod pending;
mod phase_five;
mod phase_six;
mod protocols;
mod requests;
mod retention;
mod usage;

/// What an outsider's call must answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expect {
    /// 404: the outsider cannot read the target (decision A15).
    NotFound,
    /// Success, scoped to the outsider's own tenant and access.
    NoLeak,
    /// The input is one of A's opaque tokens the outsider may hold a valid one of (a page
    /// token): 400 `invalid_request`, or a success that carries nothing of A's.
    Refused,
    /// The input is bound to tenant A (a cursor across tenants, a tenant confirmation): 400
    /// `invalid_request`, never a success.
    Invalid,
    /// The input names one of A's users: 404, or 422 `invalid_subject` (not a user of the
    /// outsider's tenant), never a success.
    UnknownSubject,
}

/// One call and its answer, rendered as text (success) or kept as the error.
#[derive(Debug)]
pub(crate) struct Case {
    pub(crate) operation: &'static str,
    label: &'static str,
    expect: Expect,
    /// Needs the admin scope: a caller without it must get 403 `insufficient_scope` first.
    admin: bool,
    /// The route may still be a contract-first stub: 501 `not_implemented` is accepted too.
    stub: bool,
    /// Needs a product permission members do not hold by default (`drive.webhooks.manage`):
    /// 403 `forbidden`, answered before any lookup, is accepted too.
    permission: bool,
    outcome: Result<String>,
}

impl Case {
    /// Why the answer breaks isolation, if it does.
    pub(crate) fn violation(&self, admin_scope: bool, markers: &Markers) -> Option<String> {
        if self.stub && self.is_stubbed() {
            return None;
        }
        if self.permission && self.is_forbidden() {
            return self
                .leak(markers)
                .map(|why| format!("{} [{}]: {why}", self.operation, self.label));
        }
        let problem = if self.admin && !admin_scope {
            self.expect_scope_denial()
        } else {
            self.expect_answer()
        };
        problem
            .or_else(|| self.leak(markers))
            .map(|why| format!("{} [{}]: {why}", self.operation, self.label))
    }

    fn is_forbidden(&self) -> bool {
        matches!(&self.outcome, Err(e) if e.code() == Some(ErrorCode::Forbidden))
    }

    fn is_stubbed(&self) -> bool {
        matches!(&self.outcome, Err(e) if e.code() == Some(ErrorCode::NotImplemented))
    }

    fn expect_scope_denial(&self) -> Option<String> {
        match &self.outcome {
            Err(e) if e.code() == Some(ErrorCode::InsufficientScope) => None,
            other => Some(format!("expected 403 insufficient_scope, got {other:?}")),
        }
    }

    fn expect_answer(&self) -> Option<String> {
        let error = self.outcome.as_ref().err();
        let fine = match self.expect {
            Expect::NotFound => error.is_some_and(is_not_found),
            Expect::NoLeak => error.is_none(),
            Expect::Refused => error.is_none_or(is_invalid),
            Expect::Invalid => error.is_some_and(is_invalid),
            Expect::UnknownSubject => error
                .is_some_and(|e| is_not_found(e) || e.code() == Some(ErrorCode::InvalidSubject)),
        };
        (!fine).then(|| format!("expected {:?}, got {:?}", self.expect, self.outcome))
    }

    /// Why an unauthenticated replay of this case did not reach a route. Authentication runs
    /// in the routes and the router's 404 fallback before it, so a matched route answers 401
    /// and a client method with a wrong path or method answers something else. `public`
    /// operations need no token and are skipped.
    pub(crate) fn unrouted(&self, public: &BTreeSet<String>) -> Option<String> {
        if public.contains(self.operation) {
            return None;
        }
        match &self.outcome {
            Err(e) if e.status() == Some(401) => None,
            other => Some(format!(
                "{} [{}]: expected 401 from the route, got {other:?}",
                self.operation, self.label
            )),
        }
    }

    /// A's data in a success body, or A's names in an error body.
    fn leak(&self, markers: &Markers) -> Option<String> {
        let (text, forbidden) = match &self.outcome {
            Ok(body) => (body.clone(), &markers.data),
            Err(e) => (format!("{e:?}"), &markers.names),
        };
        forbidden
            .iter()
            .find(|m| text.contains(m.as_str()))
            .map(|m| format!("answer carries tenant A's `{m}`: {text}"))
    }
}

/// 404 `not_found`; `HEAD` answers carry no body, so only their status shows. The router's
/// fallback for unknown paths answers the same, so [`Case::unrouted`] proves separately, with
/// an unauthenticated replay, that every call reaches its route.
fn is_not_found(error: &Error) -> bool {
    match error {
        Error::UnexpectedStatus { status, body } => *status == 404 && body.is_empty(),
        other => other.code() == Some(ErrorCode::NotFound),
    }
}

fn is_invalid(error: &Error) -> bool {
    error.code() == Some(ErrorCode::InvalidRequest)
}

fn case<T: Debug>(
    operation: &'static str,
    label: &'static str,
    expect: Expect,
    result: Result<T>,
) -> Case {
    Case {
        operation,
        label,
        expect,
        admin: false,
        stub: false,
        permission: false,
        outcome: result.map(|v| format!("{v:?}")),
    }
}

fn not_found<T: Debug>(operation: &'static str, label: &'static str, r: Result<T>) -> Case {
    case(operation, label, Expect::NotFound, r)
}

fn no_leak<T: Debug>(operation: &'static str, r: Result<T>) -> Case {
    case(operation, "own tenant", Expect::NoLeak, r)
}

fn admin(mut case: Case) -> Case {
    case.admin = true;
    case
}

/// A streamed body as text, so its content can be checked for A's data.
async fn read(stream: Result<ByteStream>) -> Result<String> {
    let bytes = stream?.bytes().await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn create(kind: CreateKind, parent_id: Uuid, target: Option<Uuid>) -> CreateFileRequest {
    CreateFileRequest {
        name: "probe".into(),
        parent_id,
        kind,
        shortcut_target_id: target,
        description: None,
    }
}

fn trash(drive_id: Uuid) -> TrashQuery {
    TrashQuery {
        drive_id,
        page_size: None,
        page_token: None,
    }
}

fn new_upload(target: UploadTarget) -> NewUpload {
    NewUpload {
        target,
        length: 5,
        mime_type: None,
    }
}

/// Who calls: a token for `subject`, in tenant A or in another tenant.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Outsider {
    pub(crate) name: &'static str,
    pub(crate) token: &'static str,
    pub(crate) subject: &'static str,
    /// A member of another tenant (otherwise a member of A without access to Alice's drives).
    pub(crate) cross_tenant: bool,
    /// Holds the `rustdrive:admin` scope.
    pub(crate) admin_scope: bool,
}

/// A caller outside tenant A's data, with a file and a cursor of its own to combine with A's
/// IDs.
pub(crate) struct Attacker {
    c: Client,
    /// For the raw reads, which see fields the client's types drop.
    http: reqwest::Client,
    base: String,
    /// `None` for the unauthenticated replay.
    token: Option<&'static str>,
    subject: &'static str,
    cross_tenant: bool,
    root: Uuid,
    file: Uuid,
    version: Uuid,
    cursor: String,
}

impl Attacker {
    pub(crate) async fn new(base: &str, who: Outsider) -> Self {
        let c = Client::new(base).unwrap().with_token(who.token);
        let drives = c.list_drives(&PageQuery::default()).await.unwrap();
        let root = drives
            .drives
            .iter()
            .find(|d| d.kind == DriveKind::Personal)
            .expect("the outsider has a personal drive")
            .root_id;
        let target = UploadTarget::NewFile {
            parent_id: root,
            name: "own.txt".into(),
        };
        let file = c.upload_file(&target, "text/plain", "own").await.unwrap();
        let version = file
            .current_version_id
            .expect("an uploaded file has a version");
        let cursor = c.start_cursor().await.unwrap().cursor;
        Self {
            c,
            http: reqwest::Client::new(),
            base: base.to_owned(),
            token: Some(who.token),
            subject: who.subject,
            cross_tenant: who.cross_tenant,
            root,
            file: file.id,
            version,
            cursor,
        }
    }

    /// The same calls without a token, for [`Case::unrouted`].
    pub(crate) fn unauthenticated(&self) -> Self {
        Self {
            c: Client::new(&self.base).unwrap(),
            http: self.http.clone(),
            base: self.base.clone(),
            token: None,
            cursor: self.cursor.clone(),
            ..*self
        }
    }

    /// `GET path?query` as raw text; an error answer becomes the client's error.
    async fn raw(&self, path: &str, query: &[(&str, &str)]) -> Result<String> {
        let request = self.http.get(format!("{}{path}", self.base)).query(query);
        self.send(request).await
    }

    /// Sends `request` with the attacker's token; an error answer becomes the client's error.
    async fn send(&self, mut request: reqwest::RequestBuilder) -> Result<String> {
        if let Some(token) = self.token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await?;
        let status = response.status();
        let body = response.text().await?;
        if status.is_success() {
            return Ok(body);
        }
        Err(match serde_json::from_str::<Problem>(&body) {
            Ok(problem) => Error::Api(Box::new(ApiError {
                problem,
                retry_after: None,
            })),
            Err(_) => Error::UnexpectedStatus {
                status: status.as_u16(),
                body,
            },
        })
    }

    /// Calls every documented operation at least once with A's IDs.
    pub(crate) async fn sweep(&self, a: &TenantA) -> Vec<Case> {
        let mut cases = self.files(a).await;
        cases.extend(self.file_changes(a).await);
        cases.extend(self.content(a).await);
        cases.extend(self.uploads(a).await);
        cases.extend(self.versions(a).await);
        cases.extend(self.drives(a).await);
        cases.extend(self.changes(a).await);
        cases.extend(self.admin(a).await);
        cases.extend(self.requests(a).await);
        cases.extend(self.raw_reads().await);
        cases.extend(self.later_phases(a).await);
        cases
    }

    /// The operations of phases 2 to 5.
    async fn later_phases(&self, a: &TenantA) -> Vec<Case> {
        let mut cases = self.links(a).await;
        cases.extend(self.pending(a).await);
        cases.extend(self.phase_three(a).await);
        cases.extend(self.protocols(a).await);
        cases.extend(self.phase_five(a).await);
        cases.extend(self.phase_six(a).await);
        cases.extend(self.operator(a).await);
        cases.extend(self.usage().await);
        cases.extend(self.retention(a).await);
        cases.extend(self.insights(a).await);
        cases
    }

    /// The tenant-wide reads again, checking the raw bodies: a field of A's the client's types
    /// do not know would otherwise go unseen.
    async fn raw_reads(&self) -> Vec<Case> {
        let raw = |op: &'static str, r: Result<String>| case(op, "raw body", Expect::NoLeak, r);
        let cursor = [("cursor", self.cursor.as_str())];
        vec![
            raw("listDrives", self.raw("/v1/drives", &[]).await),
            raw(
                "startCursor",
                self.raw("/v1/changes/start-cursor", &[]).await,
            ),
            raw("listChanges", self.raw("/v1/changes", &cursor).await),
            admin(raw("listAudit", self.raw("/v1/admin/audit", &[]).await)),
            admin(raw("listJobs", self.raw("/v1/admin/jobs", &[]).await)),
            admin(raw("keyStatus", self.raw("/v1/admin/keys", &[]).await)),
        ]
    }

    /// Listing, creating and reading files.
    async fn files(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let fields = ListFilesQuery {
            fields: Some("id,name".into()),
            ..children(a.folder)
        };
        let subfolder = create(CreateKind::Folder, a.folder, None);
        let replay = folder(FOLDER, a.root);
        let shortcut = create(CreateKind::Shortcut, self.root, Some(a.file));
        vec![
            not_found(
                "listFiles",
                "A's folder",
                c.list_files(&children(a.folder)).await,
            ),
            not_found(
                "listFiles",
                "A's folder, partial",
                c.list_files_fields(&fields).await,
            ),
            not_found(
                "createFile",
                "folder in A's folder",
                c.create_file(&subfolder, None).await,
            ),
            not_found(
                "createFile",
                "replay of A's idempotency key",
                c.create_file(&replay, Some(IDEMPOTENCY_KEY)).await,
            ),
            not_found(
                "createFile",
                "shortcut to A's file",
                c.create_file(&shortcut, None).await,
            ),
            not_found(
                "listFiles",
                "A's drive root",
                c.list_files(&children(a.root)).await,
            ),
            not_found(
                "listFiles",
                "A's shared drive root",
                c.list_files(&children(a.shared_root)).await,
            ),
            not_found("getFile", "A's file", c.get_file(a.file).await),
            not_found("getFile", "A's drive root", c.get_file(a.root).await),
            not_found(
                "getFile",
                "A's shared drive root",
                c.get_file(a.shared_root).await,
            ),
            not_found(
                "getFile",
                "A's file, partial",
                c.get_file_fields(a.file, "id,name").await,
            ),
            not_found(
                "getFile",
                "A's file, conditional",
                c.get_file_if_none_match(a.file, "\"x\"").await,
            ),
        ]
    }

    /// Changing, copying, trashing and deleting files.
    async fn file_changes(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let rename = UpdateFileRequest {
            name: Some("pwned".into()),
            ..Default::default()
        };
        let move_in = UpdateFileRequest {
            parent_id: Some(a.folder),
            ..Default::default()
        };
        let copy_in = CopyFileRequest {
            name: None,
            parent_id: Some(a.folder),
        };
        vec![
            not_found(
                "updateFile",
                "rename A's file",
                c.update_file(a.file, &rename, None).await,
            ),
            not_found(
                "updateFile",
                "move own file into A's folder",
                c.update_file(self.file, &move_in, None).await,
            ),
            not_found("deleteFile", "A's file", c.delete_file(a.file).await),
            not_found(
                "copyFile",
                "A's file",
                c.copy_file(a.file, &CopyFileRequest::default(), None).await,
            ),
            not_found(
                "copyFile",
                "own file into A's folder",
                c.copy_file(self.file, &copy_in, None).await,
            ),
            not_found("trashFile", "A's file", c.trash_file(a.file).await),
            not_found(
                "restoreFile",
                "A's trashed file",
                c.restore_file(a.trashed).await,
            ),
            not_found(
                "listTrash",
                "A's drive",
                c.list_trash(&trash(a.drive)).await,
            ),
            not_found("emptyTrash", "A's drive", c.empty_trash(a.drive).await),
        ]
    }

    async fn content(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let into_folder = UploadTarget::NewFile {
            parent_id: a.folder,
            name: "probe.txt".into(),
        };
        let new_version = UploadTarget::NewVersion { file_id: a.file };
        let theirs = DownloadOptions::default();
        let their_version = DownloadOptions {
            version_id: Some(a.versions[0]),
            ..Default::default()
        };
        let download = c.download(a.file, &theirs).await;
        let own_with_their_version = c.download(self.file, &their_version).await;
        vec![
            not_found(
                "createFile",
                "upload into A's folder",
                c.upload_file(&into_folder, "text/plain", "x").await,
            ),
            not_found(
                "createFile",
                "new version of A's file",
                c.upload_file(&new_version, "text/plain", "x").await,
            ),
            case(
                "downloadFile",
                "A's file",
                Expect::NotFound,
                read_some(download).await,
            ),
            case(
                "downloadFile",
                "own file, A's version",
                Expect::NotFound,
                read_some(own_with_their_version).await,
            ),
            not_found(
                "getFileThumbnail",
                "A's file",
                c.file_thumbnail(a.file, None).await,
            ),
        ]
    }

    async fn uploads(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let into_folder = new_upload(UploadTarget::NewFile {
            parent_id: a.folder,
            name: "probe.bin".into(),
        });
        let new_version = new_upload(UploadTarget::NewVersion { file_id: a.file });
        vec![
            no_leak("uploadOptions", c.upload_options().await),
            not_found(
                "createUpload",
                "into A's folder",
                c.create_upload(&into_folder).await,
            ),
            not_found(
                "createUpload",
                "new version of A's file",
                c.create_upload(&new_version).await,
            ),
            not_found(
                "uploadOffset",
                "A's session",
                c.upload_offset(a.upload).await,
            ),
            not_found(
                "appendChunk",
                "A's session",
                c.append_chunk(a.upload, 0, "hello").await,
            ),
            not_found(
                "terminateUpload",
                "A's session",
                c.terminate_upload(a.upload).await,
            ),
        ]
    }

    async fn versions(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let (file, oldest) = (a.file, a.versions[0]);
        let their_page = ListVersionsQuery {
            page_size: Some(1),
            page_token: Some(a.page_token.clone()),
        };
        let label = UpdateVersionRequest {
            label: Some("pwned".into()),
            keep_forever: Some(true),
        };
        vec![
            not_found(
                "listVersions",
                "A's file",
                c.list_versions(file, &ListVersionsQuery::default()).await,
            ),
            case(
                "listVersions",
                "own file, A's page token",
                Expect::Refused,
                c.list_versions(self.file, &their_page).await,
            ),
            not_found(
                "getVersion",
                "A's file and version",
                c.get_version(file, oldest).await,
            ),
            not_found(
                "getVersion",
                "own file, A's version",
                c.get_version(self.file, oldest).await,
            ),
            not_found(
                "getVersion",
                "A's file, own version",
                c.get_version(file, self.version).await,
            ),
            not_found(
                "updateVersion",
                "A's file and version",
                c.update_version(file, oldest, &label).await,
            ),
            not_found(
                "updateVersion",
                "own file, A's version",
                c.update_version(self.file, oldest, &label).await,
            ),
            not_found(
                "deleteVersion",
                "A's file and version",
                c.delete_version(file, oldest).await,
            ),
            not_found(
                "deleteVersion",
                "own file, A's version",
                c.delete_version(self.file, oldest).await,
            ),
            not_found(
                "restoreVersion",
                "A's file and version",
                c.restore_version(file, oldest).await,
            ),
            not_found(
                "restoreVersion",
                "own file, A's version",
                c.restore_version(self.file, oldest).await,
            ),
        ]
    }

    async fn drives(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let page = PageQuery::default();
        let rename = UpdateDriveRequest {
            name: Some("pwned".into()),
        };
        let organizer = PutDriveMemberRequest {
            role: DriveRole::Organizer,
        };
        let team = CreateDriveRequest {
            name: "outsider team".into(),
        };
        vec![
            no_leak("listDrives", c.list_drives(&page).await),
            no_leak("createDrive", c.create_drive(&team, None).await),
            not_found("getDrive", "A's personal drive", c.get_drive(a.drive).await),
            not_found("getDrive", "A's shared drive", c.get_drive(a.shared).await),
            not_found(
                "updateDrive",
                "A's shared drive",
                c.update_drive(a.shared, &rename).await,
            ),
            not_found(
                "listDriveMembers",
                "A's shared drive",
                c.list_drive_members(a.shared, &page).await,
            ),
            not_found(
                "putDriveMember",
                "self as organizer of A's drive",
                c.put_drive_member(a.shared, self.subject, &organizer).await,
            ),
            not_found(
                "removeDriveMember",
                "A's member",
                c.remove_drive_member(a.shared, "bob").await,
            ),
            not_found(
                "removeDriveMember",
                "A's organizer, same subject as tenant B's alice",
                c.remove_drive_member(a.shared, "alice").await,
            ),
        ]
    }

    async fn changes(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let their_cursor = ListChangesQuery {
            cursor: a.cursor.clone(),
            drive_id: None,
            page_size: None,
        };
        let their_drive = ListChangesQuery {
            cursor: self.cursor.clone(),
            drive_id: Some(a.drive),
            page_size: None,
        };
        let their_shared = ListChangesQuery {
            drive_id: Some(a.shared),
            ..their_drive.clone()
        };
        // Cursors are bound to their tenant; within it, one reads only the caller's own drives.
        let cursor_expectation = if self.cross_tenant {
            Expect::Invalid
        } else {
            Expect::NoLeak
        };
        vec![
            no_leak("startCursor", c.start_cursor().await),
            no_leak(
                "listChanges",
                c.list_changes(&ListChangesQuery {
                    cursor: self.cursor.clone(),
                    drive_id: None,
                    page_size: None,
                })
                .await,
            ),
            case(
                "listChanges",
                "A's cursor",
                cursor_expectation,
                c.list_changes(&their_cursor).await,
            ),
            not_found(
                "listChanges",
                "A's drive",
                c.list_changes(&their_drive).await,
            ),
            not_found(
                "listChanges",
                "A's shared drive",
                c.list_changes(&their_shared).await,
            ),
        ]
    }

    async fn admin(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let audit = AuditQuery::default();
        let blob = ShredRequest {
            target: ShredTarget::Blob,
            version_id: Some(a.versions[0]),
            confirm_tenant_id: None,
        };
        let tenant = ShredRequest {
            target: ShredTarget::Tenant,
            version_id: None,
            confirm_tenant_id: Some(a.tenant),
        };
        let export = read(c.export_audit(&audit).await).await;
        vec![
            admin(no_leak("listAudit", c.list_audit(&audit).await)),
            admin(no_leak("exportAudit", export)),
            admin(no_leak(
                "verifyAudit",
                c.verify_audit(&VerifyAuditRequest::default()).await,
            )),
            admin(no_leak(
                "listJobs",
                c.list_jobs(&ListJobsQuery::default()).await,
            )),
            admin(not_found(
                "requeueJob",
                "A's dead job",
                c.requeue_job(a.job).await,
            )),
            admin(no_leak("keyStatus", c.key_status().await)),
            admin(not_found(
                "shredKeys",
                "blob of A's version",
                c.shred_keys(&blob).await,
            )),
            admin(case(
                "shredKeys",
                "confirming A's tenant",
                Expect::Invalid,
                c.shred_keys(&tenant).await,
            )),
            // Last: it rotates the outsider's own keys.
            admin(no_leak("rotateKeys", c.rotate_keys().await)),
        ]
    }
}

/// A download's body as text; `None` (304) shows as empty.
async fn read_some(download: Result<Option<ByteStream>>) -> Result<String> {
    match download? {
        Some(stream) => read(Ok(stream)).await,
        None => Ok(String::new()),
    }
}
