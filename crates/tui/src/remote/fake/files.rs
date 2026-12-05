//! The fake's local disk, for the browser's local pane: an in-memory tree of directories and
//! files under [`LOCAL_HOME`], where the TUI "started".

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use time::{Duration, OffsetDateTime};

use super::{Call, EPOCH, FakeRemote};
use crate::remote::{LocalEntry, LocalFolder, RemoteError, RemoteResult};

/// The directory a fake run starts in.
pub const LOCAL_HOME: &str = "/home/demo";

/// Every local directory with its entries. A directory exists once it has an entry here.
#[derive(Debug, Default)]
pub(super) struct Local {
    dirs: BTreeMap<PathBuf, Vec<LocalEntry>>,
}

impl Local {
    /// Adds (or replaces) `entry` in `dir`, creating `dir` if needed.
    pub(super) fn put(&mut self, dir: &Path, entry: LocalEntry) {
        let entries = self.dirs.entry(dir.to_owned()).or_default();
        entries.retain(|e| e.name != entry.name);
        entries.push(entry);
    }

    pub(super) fn file(&self, path: &Path) -> Option<&LocalEntry> {
        let (dir, name) = split(path)?;
        self.dirs
            .get(dir)?
            .iter()
            .find(|e| !e.is_dir && e.name == name)
    }

    pub(super) fn has_dir(&self, dir: &Path) -> bool {
        dir == Path::new(LOCAL_HOME) || self.dirs.contains_key(dir)
    }

    fn listing(&self, dir: &Path) -> Option<Vec<LocalEntry>> {
        if !self.has_dir(dir) {
            return None;
        }
        let mut entries = self.dirs.get(dir).cloned().unwrap_or_default();
        entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
        Some(entries)
    }
}

fn split(path: &Path) -> Option<(&Path, &str)> {
    Some((path.parent()?, path.file_name()?.to_str()?))
}

/// A local entry dated `days` after the fake's epoch, so frames are stable.
pub(super) fn local_entry(name: &str, is_dir: bool, size: u64, days: i64) -> LocalEntry {
    LocalEntry {
        name: name.into(),
        is_dir,
        size,
        modified: OffsetDateTime::from_unix_timestamp(EPOCH)
            .ok()
            .map(|epoch| epoch + Duration::days(days)),
    }
}

impl FakeRemote {
    /// Adds a local directory `name` under `parent` and returns its path.
    pub fn add_local_dir(&self, parent: &Path, name: &str) -> PathBuf {
        let mut inner = self.lock();
        let path = parent.join(name);
        inner.local.put(parent, local_entry(name, true, 0, 1));
        inner.local.dirs.entry(path.clone()).or_default();
        path
    }

    /// Adds a local file of `size` bytes under `dir` and returns its path.
    pub fn add_local_file(&self, dir: &Path, name: &str, size: u64) -> PathBuf {
        let mut inner = self.lock();
        inner.local.put(dir, local_entry(name, false, size, 2));
        dir.join(name)
    }

    /// The local file at `path`, if it exists (for example after a download).
    pub fn local_file(&self, path: &Path) -> Option<LocalEntry> {
        self.lock().local.file(path).cloned()
    }

    /// The sample local files of `--demo`.
    pub(super) fn add_demo_local_files(&self) {
        let home = Path::new(LOCAL_HOME);
        let reports = self.add_local_dir(home, "reports");
        self.add_local_file(home, "notes.md", 1_200);
        self.add_local_file(home, "photo.jpg", 734_003);
        self.add_local_file(&reports, "q3.pdf", 96_000);
    }

    pub(super) fn local_folder(&self, dir: Option<PathBuf>) -> RemoteResult<LocalFolder> {
        let path = dir.unwrap_or_else(|| PathBuf::from(LOCAL_HOME));
        let inner = self.begin(Call::ListLocal(path.clone()))?;
        let entries = inner
            .local
            .listing(&path)
            .ok_or_else(|| RemoteError::Local {
                message: format!("{}: no such directory", path.display()),
            })?;
        Ok(LocalFolder { path, entries })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn listings_put_directories_first_and_start_at_home() {
        let fake = FakeRemote::demo();
        let home = fake.local_folder(None).unwrap();
        assert_eq!(home.path, Path::new(LOCAL_HOME));
        let names: Vec<_> = home.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["reports", "notes.md", "photo.jpg"]);
        let reports = fake.local_folder(Some(home.path.join("reports"))).unwrap();
        assert_eq!(reports.entries[0].name, "q3.pdf");
    }

    #[tokio::test]
    async fn an_unknown_directory_is_a_local_error() {
        let fake = FakeRemote::demo();
        let missing = fake.local_folder(Some(PathBuf::from("/nowhere")));
        assert!(matches!(missing, Err(RemoteError::Local { .. })));
    }
}
