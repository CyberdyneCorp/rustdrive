//! An in-memory [`Remote`] for the `update` and replay tests, and for `rustdrive tui --demo`.
//!
//! It behaves like the server where the screens can tell: listings leave out what the caller
//! cannot read, unknown folders are `NotFound`, and any call can be made to fail with a chosen
//! [`RemoteError`] (for example `Unavailable`, the answer when the authorization service is
//! down). The drive and feed areas extend it in `remote/fake/<area>.rs`, the admin and operator
//! areas in `remote/admin/fake.rs` and `remote/operator/fake.rs`.

mod admin;
mod auth;
mod content;
pub mod feed;
mod files;
mod search;
mod sharing;
mod transfers;
mod usage;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

pub use self::auth::{FAKE_TOKEN, FAKE_USER_CODE};
pub use self::files::LOCAL_HOME;
pub use self::sharing::FAKE_ORIGIN;
pub use self::transfers::CHUNK;
pub(crate) use self::usage::level_of;
use super::admin::fake::{self as admin_area, AdminCall, FakeAdmin};
use super::operator::fake::{self as operator_area, FakeOperator, OperatorCall};
use super::{
    ActivityBatch, AnnotationRow, AuditReport, Caller, CreatedFileRequest, CreatedLink, DeviceCode,
    DriveRemote, EntryKind, FeedRemote, FileDetails, FileRequestRow, Grant, InsightsAnswer,
    LocalFolder, NewFileRequest, NewGrant, NewLink, RemoteEntry, RemoteError, RemoteFolder,
    RemoteResult, SearchHit, SearchPage, ShareLink, Step, StorageUsage, ThumbnailAnswer, Transfer,
    Upload,
};

/// 2026-01-01T00:00:00Z: entries are dated from here, one day apart, so frames are stable.
const EPOCH: i64 = 1_767_225_600;

/// One call the screens made, recorded in order.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Call {
    PersonalRoot,
    ListFolder(Uuid),
    // Files: the local pane (`fake/files.rs`).
    ListLocal(PathBuf),
    // Auth (`fake/auth.rs`).
    StartLogin,
    FinishLogin,
    Me,
    // Transfers (`fake/transfers.rs`).
    StartUpload { source: PathBuf, folder: Uuid },
    UploadChunk { source: PathBuf, offset: u64 },
    CancelUpload(Uuid),
    StartDownload { file: Uuid, dest: PathBuf },
    DownloadChunk { file: Uuid, offset: u64 },
    CancelDownload(PathBuf),
    LoadQueue,
    SaveQueue,
    // Storage usage (`fake/usage.rs`).
    Usage,
    // Content (`fake/content.rs`).
    FileDetails(Uuid),
    ReadText(Uuid),
    ReadBytes(Uuid),
    Thumbnail(Uuid),
    Insights(Uuid),
    Annotations(Uuid),
    // Sharing (`fake/sharing.rs`): by node, except removals, revocations and closings, which
    // name the grant, link or request.
    ListGrants(Uuid),
    AddGrant(Uuid),
    RemoveGrant(Uuid),
    ListLinks(Uuid),
    CreateLink(Uuid),
    RevokeLink(Uuid),
    ListFileRequests(Uuid),
    CreateFileRequest(Uuid),
    CloseFileRequest(Uuid),
    // Search, feed and admin (`fake/search.rs`, `fake/feed.rs`, `fake/admin.rs`).
    Search(String),
    RecentFiles,
    NextActivity,
    CommitActivity,
    VerifyAudit,
    // Tenant admin and operator (`remote/admin/fake.rs`, `remote/operator/fake.rs`).
    Admin(AdminCall),
    Operator(OperatorCall),
}

#[derive(Debug, Default)]
pub struct FakeRemote {
    inner: Mutex<Inner>,
}

/// The fake's data, behind one lock. The admin and operator areas, outside this module, reach
/// their own fields only.
#[derive(Debug, Default)]
pub(crate) struct Inner {
    next_id: u128,
    root: Option<RemoteFolder>,
    /// Every folder's children, with whether the caller can read each.
    folders: HashMap<Uuid, Vec<(RemoteEntry, bool)>>,
    failures: HashMap<Call, RemoteError>,
    calls: Vec<Call>,
    local: files::Local,
    auth: auth::Auth,
    transfers: transfers::Transfers,
    content: content::Content,
    sharing: sharing::Sharing,
    feed: feed::FakeFeed,
    /// The report audit verification returns; `None` passes.
    audit: Option<AuditReport>,
    /// What `usage` answers; `None`: not found. The admin area's overview shows it too.
    pub(crate) usage: Option<StorageUsage>,
    pub(crate) admin: FakeAdmin,
    pub(crate) operator: FakeOperator,
}

impl FakeRemote {
    /// A personal drive whose root folder is `name`, with nothing in it.
    pub fn with_root(name: &str) -> Self {
        let fake = Self::default();
        {
            let mut inner = fake.lock();
            let id = inner.id();
            let folder = RemoteFolder {
                id,
                name: name.into(),
                parent: None,
            };
            inner.root = Some(folder);
            inner.folders.insert(id, Vec::new());
        }
        fake
    }

    /// A small sample drive, for `rustdrive tui --demo` and the replay tests.
    pub fn demo() -> Self {
        let fake = Self::with_root("My Drive");
        let root = fake.root_id();
        let projects = fake.add_folder(root, "projects");
        let photos = fake.add_folder(root, "photos");
        let readme = fake.add_file(root, "README.md", 2_048);
        fake.add_demo_content(readme);
        fake.add_file(root, "budget.xlsx", 48_213);
        fake.add_file(projects, "plan.md", 5_120);
        fake.add_file(projects, "notes.txt", 312);
        fake.add_file(photos, "offsite-2026.png", 1_843_200);
        fake.add_file(photos, "whiteboard.jpg", 921_600);
        fake.add_demo_local_files();
        feed::demo(&fake);
        admin_area::demo(&fake);
        operator_area::demo(&fake);
        fake
    }

    /// The root folder of the personal drive.
    ///
    /// # Panics
    /// If the fake was built without a root ([`FakeRemote::default`]).
    pub fn root_id(&self) -> Uuid {
        self.lock()
            .root
            .as_ref()
            .map(|root| root.id)
            .expect("the fake has a personal drive")
    }

    /// Adds a readable folder under `parent` and returns its ID.
    pub fn add_folder(&self, parent: Uuid, name: &str) -> Uuid {
        let mut inner = self.lock();
        let entry = inner.entry(name, EntryKind::Folder, 0);
        inner.folders.insert(entry.id, Vec::new());
        inner.attach(parent, entry, true)
    }

    /// Adds a readable file under `parent` and returns its ID.
    pub fn add_file(&self, parent: Uuid, name: &str, size: u64) -> Uuid {
        let mut inner = self.lock();
        let entry = inner.entry(name, EntryKind::File, size);
        inner.attach(parent, entry, true)
    }

    /// Adds a file under `parent` that the caller cannot read: listings never return it.
    pub fn add_unreadable_file(&self, parent: Uuid, name: &str) -> Uuid {
        let mut inner = self.lock();
        let entry = inner.entry(name, EntryKind::File, 1);
        inner.attach(parent, entry, false)
    }

    /// Marks an entry as shared.
    pub fn share(&self, id: Uuid) {
        let mut inner = self.lock();
        let rows = inner.folders.values_mut().flatten();
        for (entry, _) in rows.filter(|(entry, _)| entry.id == id) {
            entry.shared = true;
        }
    }

    /// Makes every later `call` fail with `error` until [`FakeRemote::recover`].
    pub fn fail(&self, call: Call, error: RemoteError) {
        self.lock().failures.insert(call, error);
    }

    pub fn recover(&self, call: &Call) {
        self.lock().failures.remove(call);
    }

    /// The calls made so far, in order.
    pub fn calls(&self) -> Vec<Call> {
        self.lock().calls.clone()
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records `call` and returns its injected failure, if any.
    pub(crate) fn begin(&self, call: Call) -> Result<MutexGuard<'_, Inner>, RemoteError> {
        let mut inner = self.lock();
        let failure = inner.failures.get(&call).cloned();
        inner.calls.push(call);
        match failure {
            Some(error) => Err(error),
            None => Ok(inner),
        }
    }
}

impl Inner {
    fn id(&mut self) -> Uuid {
        self.next_id += 1;
        Uuid::from_u128(self.next_id)
    }

    fn entry(&mut self, name: &str, kind: EntryKind, size: u64) -> RemoteEntry {
        let id = self.id();
        let days = i64::try_from(self.next_id).unwrap_or(0);
        RemoteEntry {
            id,
            name: name.into(),
            kind,
            size,
            modified: OffsetDateTime::from_unix_timestamp(EPOCH)
                .unwrap_or(OffsetDateTime::UNIX_EPOCH)
                + Duration::days(days),
            version: (kind == EntryKind::File).then(|| Uuid::from_u128(self.next_id + 1_000_000)),
            shared: false,
        }
    }

    fn attach(&mut self, parent: Uuid, entry: RemoteEntry, readable: bool) -> Uuid {
        let id = entry.id;
        self.folders
            .get_mut(&parent)
            .expect("the parent folder exists in the fake")
            .push((entry, readable));
        id
    }
}

#[async_trait]
impl DriveRemote for FakeRemote {
    async fn personal_root(&self) -> RemoteResult<RemoteFolder> {
        let inner = self.begin(Call::PersonalRoot)?;
        inner.root.clone().ok_or(RemoteError::NotFound)
    }

    async fn list_folder(&self, folder: Uuid) -> RemoteResult<Vec<RemoteEntry>> {
        let inner = self.begin(Call::ListFolder(folder))?;
        let children = inner.folders.get(&folder).ok_or(RemoteError::NotFound)?;
        Ok(children
            .iter()
            .filter(|(_, readable)| *readable)
            .map(|(entry, _)| entry.clone())
            .collect())
    }

    async fn list_local(&self, dir: Option<PathBuf>) -> RemoteResult<LocalFolder> {
        self.local_folder(dir)
    }

    async fn start_login(&self, admin: bool) -> RemoteResult<DeviceCode> {
        self.device_code(admin)
    }

    async fn finish_login(&self) -> RemoteResult<()> {
        self.approve().await
    }

    async fn me(&self) -> RemoteResult<Caller> {
        self.caller()
    }

    async fn usage(&self) -> RemoteResult<StorageUsage> {
        self.read_usage()
    }

    async fn start_upload(&self, source: &Path, folder: Uuid, name: &str) -> RemoteResult<Upload> {
        self.begin_upload(source, folder, name)
    }

    async fn upload_chunk(&self, source: &Path, upload: Uuid, offset: u64) -> RemoteResult<Step> {
        self.send_chunk(source, upload, offset)
    }

    async fn cancel_upload(&self, transfer: &Transfer, upload: Option<Uuid>) -> RemoteResult<()> {
        self.drop_upload(transfer, upload)
    }

    async fn start_download(&self, transfer: &Transfer) -> RemoteResult<u64> {
        self.begin_download(transfer)
    }

    async fn download_chunk(&self, transfer: &Transfer, offset: u64) -> RemoteResult<Step> {
        self.fetch_chunk(transfer, offset)
    }

    async fn cancel_download(&self, transfer: &Transfer) -> RemoteResult<()> {
        self.drop_download(transfer)
    }

    async fn load_queue(&self) -> RemoteResult<Vec<Transfer>> {
        self.saved_queue()
    }

    async fn save_queue(&self, transfers: Vec<Transfer>) -> RemoteResult<()> {
        self.keep_queue(transfers)
    }

    async fn file_details(&self, file: Uuid) -> RemoteResult<FileDetails> {
        self.details(file)
    }

    async fn read_text(&self, file: Uuid, limit: u64) -> RemoteResult<Option<String>> {
        self.text(file, limit)
    }

    async fn read_bytes(&self, file: Uuid, limit: u64) -> RemoteResult<Vec<u8>> {
        self.bytes(file, limit)
    }

    async fn thumbnail(&self, file: Uuid) -> RemoteResult<ThumbnailAnswer> {
        self.thumbnail_answer(file)
    }

    async fn insights(&self, file: Uuid) -> RemoteResult<InsightsAnswer> {
        self.insights_answer(file)
    }

    async fn annotations(&self, file: Uuid) -> RemoteResult<Vec<AnnotationRow>> {
        self.annotation_rows(file)
    }

    async fn list_grants(&self, node: Uuid) -> RemoteResult<Vec<Grant>> {
        self.grants(node)
    }

    async fn add_grant(&self, node: Uuid, grant: NewGrant) -> RemoteResult<Grant> {
        self.add(node, grant)
    }

    async fn remove_grant(&self, node: Uuid, grant: Uuid) -> RemoteResult<()> {
        self.remove(node, grant)
    }

    async fn list_links(&self, node: Uuid) -> RemoteResult<Vec<ShareLink>> {
        self.links(node)
    }

    async fn create_link(&self, node: Uuid, link: NewLink) -> RemoteResult<CreatedLink> {
        self.new_link(node, link)
    }

    async fn revoke_link(&self, link: Uuid) -> RemoteResult<()> {
        self.revoke(link)
    }

    async fn list_file_requests(&self, folder: Uuid) -> RemoteResult<Vec<FileRequestRow>> {
        self.requests(folder)
    }

    async fn create_file_request(
        &self,
        folder: Uuid,
        request: NewFileRequest,
    ) -> RemoteResult<CreatedFileRequest> {
        self.new_request(folder, request)
    }

    async fn close_file_request(&self, request: Uuid) -> RemoteResult<()> {
        self.close(request)
    }

    async fn search(&self, query: &str) -> RemoteResult<SearchPage> {
        let inner = self.begin(Call::Search(query.to_owned()))?;
        Ok(search::search(&inner, query))
    }

    async fn recent_files(
        &self,
        since: OffsetDateTime,
        limit: usize,
    ) -> RemoteResult<Vec<SearchHit>> {
        let inner = self.begin(Call::RecentFiles)?;
        Ok(search::recent(&inner, since, limit))
    }

    async fn verify_audit(&self) -> RemoteResult<AuditReport> {
        let inner = self.begin(Call::VerifyAudit)?;
        Ok(admin::report(&inner))
    }
}

#[async_trait]
impl FeedRemote for FakeRemote {
    async fn next_activity(&self) -> RemoteResult<ActivityBatch> {
        let batch = self.begin(Call::NextActivity)?.feed.next();
        if batch == ActivityBatch::default() {
            feed::idle();
        }
        Ok(batch)
    }

    async fn commit_activity(&self) -> RemoteResult<()> {
        self.begin(Call::CommitActivity)?.feed.commit();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn listings_leave_out_unreadable_children() {
        let fake = FakeRemote::with_root("root");
        let root = fake.root_id();
        fake.add_file(root, "visible.txt", 3);
        fake.add_unreadable_file(root, "secret.txt");
        let names: Vec<_> = fake
            .list_folder(root)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(names, ["visible.txt"]);
    }

    #[tokio::test]
    async fn injected_failures_last_until_recovered_and_calls_are_recorded() {
        let fake = FakeRemote::demo();
        let root = fake.root_id();
        let unavailable = RemoteError::Unavailable { retry_after: None };
        fake.fail(Call::ListFolder(root), unavailable.clone());
        assert_eq!(fake.list_folder(root).await, Err(unavailable.clone()));
        assert_eq!(fake.list_folder(root).await, Err(unavailable));
        fake.recover(&Call::ListFolder(root));
        assert_eq!(fake.list_folder(root).await.unwrap().len(), 4);
        assert_eq!(fake.calls(), vec![Call::ListFolder(root); 3]);
    }

    #[tokio::test]
    async fn an_unknown_folder_is_not_found() {
        let fake = FakeRemote::demo();
        assert_eq!(
            fake.list_folder(Uuid::nil()).await,
            Err(RemoteError::NotFound)
        );
    }
}
