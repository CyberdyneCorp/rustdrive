//! An in-memory [`Remote`] for the `update` and replay tests, and for `rustdrive tui --demo`.
//!
//! It behaves like the server where the screens can tell: listings leave out what the caller
//! cannot read, unknown folders are `NotFound`, and any call can be made to fail with a chosen
//! [`RemoteError`] (for example `Unavailable`, the answer when the authorization service is
//! down). Each area extends it in `remote/fake/<area>.rs`.

mod admin;
pub mod feed;
mod search;

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::{
    ActivityBatch, AuditReport, EntryKind, Remote, RemoteEntry, RemoteError, RemoteFolder,
    RemoteResult, SearchPage,
};

/// 2026-01-01T00:00:00Z: entries are dated from here, one day apart, so frames are stable.
const EPOCH: i64 = 1_767_225_600;

/// One call the screens made, recorded in order.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Call {
    PersonalRoot,
    ListFolder(Uuid),
    Search(String),
    NextActivity,
    CommitActivity,
    VerifyAudit,
}

#[derive(Debug, Default)]
pub struct FakeRemote {
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    next_id: u128,
    root: Option<RemoteFolder>,
    /// Every folder's children, with whether the caller can read each.
    folders: HashMap<Uuid, Vec<(RemoteEntry, bool)>>,
    failures: HashMap<Call, RemoteError>,
    calls: Vec<Call>,
    feed: feed::FakeFeed,
    /// The report audit verification returns; `None` passes.
    audit: Option<AuditReport>,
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
        fake.add_folder(root, "photos");
        fake.add_file(root, "README.md", 2_048);
        fake.add_file(root, "budget.xlsx", 48_213);
        fake.add_file(projects, "plan.md", 5_120);
        fake.add_file(projects, "notes.txt", 312);
        feed::demo(&fake);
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

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records `call` and returns its injected failure, if any.
    fn begin(&self, call: Call) -> Result<MutexGuard<'_, Inner>, RemoteError> {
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
impl Remote for FakeRemote {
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

    async fn search(&self, query: &str) -> RemoteResult<SearchPage> {
        let inner = self.begin(Call::Search(query.to_owned()))?;
        Ok(search::search(&inner, query))
    }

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

    async fn verify_audit(&self) -> RemoteResult<AuditReport> {
        let inner = self.begin(Call::VerifyAudit)?;
        Ok(admin::report(&inner))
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
