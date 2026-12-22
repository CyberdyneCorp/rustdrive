//! Tenant A's data, created through the client as its users would, and a snapshot of it to
//! prove the sweep changed nothing.

use rustdrive_client::types::PageQuery;
use rustdrive_client::types::admin::{AuditQuery, JobState, ListJobsQuery};
use rustdrive_client::types::drives::{
    CreateDriveRequest, DriveKind, DriveRole, PutDriveMemberRequest,
};
use rustdrive_client::types::file_requests::CreateFileRequestRequest;
use rustdrive_client::types::files::{CreateFileRequest, CreateKind, ListFilesQuery, TrashQuery};
use rustdrive_client::types::insights::PutAdminAi;
use rustdrive_client::types::labels::CreateLabelRequest;
use rustdrive_client::types::legal_holds::{HoldFilter, HoldOn, ListHoldsQuery, PlaceHoldRequest};
use rustdrive_client::types::links::{CreateLinkRequest, LinkRole};
use rustdrive_client::types::metadata::RegisterMetadataSchemaRequest;
use rustdrive_client::types::retention::{
    Forever, PutRetentionPolicyRequest, RetentionRules, TrashDays,
};
use rustdrive_client::types::sharing::CreateGroupRequest;
use rustdrive_client::types::usage::ListUserUsageQuery;
use rustdrive_client::types::versions::ListVersionsQuery;
use rustdrive_client::{Client, DownloadOptions, InsightsAnswer, NewUpload, UploadTarget};
use serde_json::json;
use uuid::Uuid;

use crate::Stack;

/// Content of the file's current version; it must never reach an outsider.
const SECRET: &str = "alpha secret content v3";

/// The `Idempotency-Key` Alice created her folder with; an outsider replaying it must not get
/// her stored response.
pub(crate) const IDEMPOTENCY_KEY: &str = "alpha-folder-key";
/// The name of Alice's folder.
pub(crate) const FOLDER: &str = "alpha-secret-folder";
/// The title of the file request on Alice's folder.
const REQUEST: &str = "alpha-secret-request";

/// The name of the legal hold on Alice's file.
pub(crate) const HOLD: &str = "alpha-secret-hold";
/// Its reason.
const HOLD_REASON: &str = "alpha-secret-reason";

/// A's names and content (every body starts with its file's name or with this phrase).
const NAMES: [&str; 11] = [
    FOLDER,
    REQUEST,
    "alpha-secret.txt",
    "alpha-trashed.txt",
    "alpha-secret-team",
    "alpha-pending.bin",
    "alpha secret content",
    GROUP,
    SCHEMA_TITLE,
    HOLD,
    HOLD_REASON,
];

/// A's group, administered by its admin.
const GROUP: &str = "alpha-secret-group";

/// The title of A's `legal.contract` schema, registered by its admin.
const SCHEMA_TITLE: &str = "alpha-secret-schema";
/// A's label, on the file. Not a marker: the catalog is tenant-wide, so a member of A sees it;
/// the label sweep checks that another tenant does not.
const LABEL: &str = "alpha-secret-label";

/// What must never appear in an answer to an outsider.
#[derive(Debug, Default)]
pub(crate) struct Markers {
    /// A's IDs, names, content and audit hashes: none may appear in a success body.
    pub(crate) data: Vec<String>,
    /// A's names and content: none may appear in an error body either (an error may echo
    /// the IDs the caller sent).
    pub(crate) names: Vec<String>,
}

/// Tenant A's IDs the sweep aims at.
#[derive(Debug)]
pub(crate) struct TenantA {
    pub(crate) tenant: Uuid,
    pub(crate) drive: Uuid,
    pub(crate) root: Uuid,
    pub(crate) shared: Uuid,
    pub(crate) shared_root: Uuid,
    pub(crate) folder: Uuid,
    pub(crate) file: Uuid,
    /// The file's versions, oldest first.
    pub(crate) versions: Vec<Uuid>,
    pub(crate) trashed: Uuid,
    pub(crate) upload: Uuid,
    /// A view link on the file.
    pub(crate) link: Uuid,
    /// A file request on the folder.
    pub(crate) request: Uuid,
    pub(crate) cursor: String,
    /// A page token handed to Alice (`listVersions` of the file).
    pub(crate) page_token: String,
    pub(crate) job: Uuid,
    pub(crate) group: Uuid,
    /// A catalog label, attached to the file.
    pub(crate) label: Uuid,
    /// A legal hold on the file.
    pub(crate) hold: Uuid,
    pub(crate) markers: Markers,
}

impl TenantA {
    /// Seeds A as Alice (tree, versions, upload, link, shared drive, file request) and its admin
    /// (group, rotation, job, audit log).
    pub(crate) async fn seed(stack: &impl Stack, alice: &Client, admin: &Client) -> Self {
        let cursor = alice.start_cursor().await.unwrap().cursor;
        let (drive, root) = personal_drive(alice).await;
        let folder = alice
            .create_file(&folder(FOLDER, root), Some(IDEMPOTENCY_KEY))
            .await
            .unwrap()
            .id;
        let (file, versions) = file_with_versions(alice, folder).await;
        let trashed = trashed_file(alice, folder).await;
        let (shared, shared_root) = shared_drive(alice).await;
        let upload = pending_upload(alice, folder).await;
        let page_token = second_page_token(alice, file).await;
        let (link, request, group) = sharing_objects(alice, admin, file, folder).await;
        let label = metadata_objects(alice, admin, file).await;
        let hold = retention_objects(admin, file, folder).await;
        let rotation = admin.rotate_keys().await.unwrap().id;
        // Last: the audit chain takes in every event above.
        let job = stack.seed_admin_data().await;
        let mut a = Self {
            tenant: stack.tenant_a(),
            drive,
            root,
            shared,
            shared_root,
            folder,
            file,
            versions,
            trashed,
            upload,
            link,
            request,
            cursor,
            page_token,
            job,
            group,
            label,
            hold,
            markers: Markers::default(),
        };
        a.markers = a.markers(rotation, audit_hashes(admin).await);
        a
    }

    fn markers(&self, rotation: Uuid, audit_hashes: Vec<String>) -> Markers {
        let names: Vec<String> = NAMES.iter().map(|n| (*n).to_owned()).collect();
        let ids = [
            self.tenant,
            self.drive,
            self.root,
            self.shared,
            self.shared_root,
            self.folder,
            self.file,
            self.trashed,
            self.upload,
            self.link,
            self.request,
            self.job,
            self.group,
            self.hold,
            rotation,
        ];
        let ids = ids.iter().chain(&self.versions).map(Uuid::to_string);
        Markers {
            data: names
                .iter()
                .cloned()
                .chain(ids)
                .chain(audit_hashes)
                .collect(),
            names,
        }
    }

    /// Everything the sweep could have changed, as Alice and A's admin see it.
    pub(crate) async fn snapshot(&self, alice: &Client, admin: &Client) -> Vec<String> {
        let page = PageQuery::default();
        let dead = ListJobsQuery {
            state: Some(JobState::Dead),
            ..Default::default()
        };
        let mut state = self.tree_snapshot(alice).await;
        state.extend([
            format!("{:?}", alice.list_drives(&page).await.unwrap()),
            format!(
                "{:?}",
                alice.list_drive_members(self.shared, &page).await.unwrap()
            ),
            format!("{:?}", admin.list_jobs(&dead).await.unwrap()),
            format!("{:?}", admin.key_status().await.unwrap()),
            content(alice, self.file).await,
            self.sharing_snapshot(alice, admin).await,
            self.requests(alice).await,
            format!("{:?}", admin.list_metadata_schemas(&page).await.unwrap()),
            self.label_snapshot(alice).await,
            caps(admin).await,
            self.retention_snapshot(admin).await,
            format!("{:?}", admin.get_admin_ai().await.unwrap()),
            format!("{:?}", alice.file_insights(self.file).await.unwrap()),
        ]);
        state
    }

    /// A's files, folders, trash, versions and pending upload.
    async fn tree_snapshot(&self, alice: &Client) -> Vec<String> {
        let trash = TrashQuery {
            drive_id: self.drive,
            page_size: None,
            page_token: None,
        };
        vec![
            format!("{:?}", alice.get_file(self.file).await.unwrap()),
            format!("{:?}", alice.get_file(self.trashed).await.unwrap()),
            format!(
                "{:?}",
                alice.list_files(&children(self.root)).await.unwrap()
            ),
            format!(
                "{:?}",
                alice.list_files(&children(self.shared_root)).await.unwrap()
            ),
            format!(
                "{:?}",
                alice.list_files(&children(self.folder)).await.unwrap()
            ),
            format!("{:?}", alice.list_trash(&trash).await.unwrap()),
            format!(
                "{:?}",
                alice
                    .list_versions(self.file, &ListVersionsQuery::default())
                    .await
                    .unwrap()
            ),
            format!("{:?}", alice.upload_offset(self.upload).await.unwrap()),
        ]
    }

    /// The file's grants and links, and A's group with its members.
    async fn sharing_snapshot(&self, alice: &Client, admin: &Client) -> String {
        let page = PageQuery::default();
        format!(
            "{:?} {:?} {:?} {:?}",
            alice.list_permissions(self.file, &page).await.unwrap(),
            alice.list_links(self.file, &page).await.unwrap(),
            admin.list_groups(&page).await.unwrap(),
            admin.list_group_members(self.group, &page).await.unwrap(),
        )
    }

    /// A's retention policies, its holds (lifted ones too) and what its hold is on.
    async fn retention_snapshot(&self, admin: &Client) -> String {
        let all = ListHoldsQuery {
            state: Some(HoldFilter::All),
            ..ListHoldsQuery::default()
        };
        let page = PageQuery::default();
        format!(
            "{:?} {:?} {:?}",
            admin.list_retention_policies().await.unwrap(),
            admin.list_legal_holds(&all).await.unwrap(),
            admin
                .list_legal_hold_targets(self.hold, &page)
                .await
                .unwrap(),
        )
    }

    /// A's label as Alice lists it. Members of A may add labels to the catalog, so only this
    /// one is compared.
    async fn label_snapshot(&self, alice: &Client) -> String {
        let page = PageQuery {
            page_size: Some(100),
            page_token: None,
        };
        let list = alice.list_labels(&page).await.unwrap();
        let label = list.labels.iter().find(|l| l.id == self.label);
        format!("{label:?}")
    }

    /// The folder's file requests, as Alice lists them.
    async fn requests(&self, alice: &Client) -> String {
        let page = PageQuery::default();
        let list = alice.list_file_requests(self.folder, &page).await.unwrap();
        format!("{list:?}")
    }
}

/// A view link on `file`, a file request on `folder` and a group: Alice's and the admin's
/// phase-2 objects.
async fn sharing_objects(
    alice: &Client,
    admin: &Client,
    file: Uuid,
    folder: Uuid,
) -> (Uuid, Uuid, Uuid) {
    let link = view_link(alice, file).await;
    let request = file_request(alice, folder).await;
    let group = CreateGroupRequest { name: GROUP.into() };
    let group = admin.create_group(&group).await.unwrap().id;
    (link, request, group)
}

/// What A knows about `file`: the `legal.contract` schema, insights asked for, and [`LABEL`];
/// returns the label.
async fn metadata_objects(alice: &Client, admin: &Client, file: Uuid) -> Uuid {
    register_schema(admin).await;
    insights_asked_for(alice, admin, file).await;
    labeled(alice, file).await
}

/// The consent to the provider both stacks configure.
pub(crate) fn ai_consent() -> PutAdminAi {
    let provider = rustdrive_application::usecases::ai::testing::provider();
    PutAdminAi {
        enabled: true,
        provider_id: Some(provider.id.to_string()),
        notice_sha256: Some(provider.notice.to_string()),
    }
}

/// A's consent to AI, and insights of `file` asked for: no worker runs, so they stay queued.
async fn insights_asked_for(alice: &Client, admin: &Client, file: Uuid) {
    admin.put_admin_ai(&ai_consent()).await.unwrap();
    let asked = alice.request_file_insights(file).await.unwrap();
    assert!(matches!(asked, InsightsAnswer::Pending { .. }), "{asked:?}");
}

/// A policy on `folder` that keeps more, and [`HOLD`] on `file`; returns the hold.
async fn retention_objects(admin: &Client, file: Uuid, folder: Uuid) -> Uuid {
    let keep = PutRetentionPolicyRequest {
        rules: RetentionRules {
            trash_days: Some(TrashDays::Forever(Forever::Forever)),
            ..RetentionRules::default()
        },
        confirmation_token: None,
    };
    let scope = folder.to_string();
    admin.put_retention_policy(&scope, &keep).await.unwrap();
    let hold = PlaceHoldRequest {
        name: HOLD.into(),
        reason: HOLD_REASON.into(),
        targets: vec![HoldOn::NodeId(file)],
    };
    admin.place_legal_hold(&hold).await.unwrap().hold.id
}

/// A's `legal.contract` schema, the namespace the sweep asks for.
async fn register_schema(admin: &Client) {
    let schema = RegisterMetadataSchemaRequest {
        namespace: "legal.contract".into(),
        schema: json!({"title": SCHEMA_TITLE, "type": "object"}),
    };
    admin.register_metadata_schema(&schema).await.unwrap();
}

/// [`LABEL`] in A's catalog, attached to `file`; returns its id.
async fn labeled(alice: &Client, file: Uuid) -> Uuid {
    let request = CreateLabelRequest {
        name: LABEL.into(),
        color: "#2e7d32".into(),
    };
    let label = alice.create_label(&request).await.unwrap().id;
    alice.attach_label(file, label).await.unwrap();
    label
}

/// The file's current content.
async fn content(alice: &Client, file: Uuid) -> String {
    let bytes = alice
        .download(file, &DownloadOptions::default())
        .await
        .unwrap()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

pub(crate) fn folder(name: &str, parent_id: Uuid) -> CreateFileRequest {
    CreateFileRequest {
        name: name.into(),
        parent_id,
        kind: CreateKind::Folder,
        shortcut_target_id: None,
        description: None,
    }
}

pub(crate) fn children(parent_id: Uuid) -> ListFilesQuery {
    ListFilesQuery {
        parent_id: Some(parent_id),
        ..ListFilesQuery::default()
    }
}

/// Alice's personal drive and its root folder.
async fn personal_drive(alice: &Client) -> (Uuid, Uuid) {
    let drives = alice.list_drives(&PageQuery::default()).await.unwrap();
    let personal = drives
        .drives
        .iter()
        .find(|d| d.kind == DriveKind::Personal)
        .expect("alice has a personal drive");
    (personal.id, personal.root_id)
}

async fn upload(alice: &Client, parent_id: Uuid, name: &str) -> Uuid {
    let target = UploadTarget::NewFile {
        parent_id,
        name: name.into(),
    };
    let body = format!("{name} body");
    alice
        .upload_file(&target, "text/plain", body)
        .await
        .unwrap()
        .id
}

/// `alpha-trashed.txt`, in the trash.
async fn trashed_file(alice: &Client, parent_id: Uuid) -> Uuid {
    let file = upload(alice, parent_id, "alpha-trashed.txt").await;
    alice.trash_file(file).await.unwrap();
    file
}

/// `alpha-secret.txt` at three versions, the last holding [`SECRET`]; returns the file and
/// its versions, oldest first.
async fn file_with_versions(alice: &Client, parent_id: Uuid) -> (Uuid, Vec<Uuid>) {
    let file = upload(alice, parent_id, "alpha-secret.txt").await;
    for body in ["alpha secret content v2", SECRET] {
        let target = UploadTarget::NewVersion { file_id: file };
        alice
            .upload_file(&target, "text/plain", body)
            .await
            .unwrap();
    }
    let list = alice
        .list_versions(file, &ListVersionsQuery::default())
        .await
        .unwrap();
    let mut versions: Vec<_> = list.versions.iter().map(|v| (v.number, v.id)).collect();
    versions.sort_unstable();
    assert_eq!(versions.len(), 3);
    (file, versions.into_iter().map(|(_, id)| id).collect())
}

/// `alpha-secret-team`, organized by Alice, with Bob as a member; returns it and its root.
async fn shared_drive(alice: &Client) -> (Uuid, Uuid) {
    let team = CreateDriveRequest {
        name: "alpha-secret-team".into(),
    };
    let drive = alice.create_drive(&team, None).await.unwrap();
    let member = PutDriveMemberRequest {
        role: DriveRole::Member,
    };
    alice
        .put_drive_member(drive.id, "bob", &member)
        .await
        .unwrap();
    (drive.id, drive.root_id)
}

/// An open tus session for `alpha-pending.bin`, nothing written yet.
async fn view_link(alice: &Client, file: Uuid) -> Uuid {
    let request = CreateLinkRequest {
        role: LinkRole::View,
        expires_at: None,
        password: None,
        max_downloads: None,
    };
    alice.create_link(file, &request).await.unwrap().link.id
}

async fn pending_upload(alice: &Client, parent_id: Uuid) -> Uuid {
    let upload = NewUpload {
        target: UploadTarget::NewFile {
            parent_id,
            name: "alpha-pending.bin".into(),
        },
        length: 64,
        mime_type: None,
    };
    alice.create_upload(&upload).await.unwrap()
}

/// [`REQUEST`] on the folder; returns its id.
async fn file_request(alice: &Client, folder: Uuid) -> Uuid {
    let request = CreateFileRequestRequest {
        title: REQUEST.into(),
        ..CreateFileRequestRequest::default()
    };
    alice
        .create_file_request(folder, &request)
        .await
        .unwrap()
        .request
        .id
}

/// The token of the second page of `file`'s versions.
async fn second_page_token(alice: &Client, file: Uuid) -> String {
    let first = ListVersionsQuery {
        page_size: Some(1),
        page_token: None,
    };
    alice
        .list_versions(file, &first)
        .await
        .unwrap()
        .next_page_token
        .expect("the file has three versions")
}

/// The entry hashes of A's audit log.
async fn audit_hashes(admin: &Client) -> Vec<String> {
    let audit = admin.list_audit(&AuditQuery::default()).await.unwrap();
    assert!(!audit.entries.is_empty(), "A's audit log has entries");
    audit.entries.into_iter().map(|e| e.entry_hash).collect()
}

/// A's users with a storage cap: the sweep must store none. Usage itself may change, since
/// mallory, a member of A, uploads to her own drive.
async fn caps(admin: &Client) -> String {
    let users = admin
        .list_user_usage(&ListUserUsageQuery::default())
        .await
        .unwrap();
    let capped: Vec<_> = users
        .users
        .into_iter()
        .filter(|u| u.cap_bytes.is_some())
        .map(|u| (u.subject, u.cap_bytes))
        .collect();
    format!("caps: {capped:?}")
}
